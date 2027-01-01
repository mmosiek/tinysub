use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, channel};
use std::thread;

use anyhow::{Context, Result};
use slint::{ComponentHandle, Model as _, ModelRc};

use crate::models::{self, Model};
use crate::storage::data_dir;
use crate::{App, MainWindow, ModelEntry, ModelState, Models};

pub struct Download {
    model: Model,
    progress: f32,
    /// Dropping it cancels the download.
    updates: Receiver<Update>,
}

enum Update {
    Progress(f32),
    Finished(Result<()>),
}

pub fn connect(ui: &MainWindow, app: &Rc<App>) {
    let models = ui.global::<Models>();
    models.set_entries(ModelRc::from(app.model_entries.clone()));

    let this = app.clone();
    models.on_refresh(move || {
        this.ui().global::<Models>().set_message("".into());
        this.refresh_models();
    });
    let this = app.clone();
    models.on_download(move |id| {
        if let Some(model) = Model::find(&id) {
            this.speak_after_download.set(false);
            this.download(model);
        }
    });
    let this = app.clone();
    models.on_cancel(move |id| {
        this.downloads.borrow_mut().retain(|download| id != download.model.id());
        this.refresh_models();
    });
    let this = app.clone();
    models.on_delete(move |id| {
        if let Some(model) = Model::find(&id) {
            this.delete(model);
        }
    });
    let this = app.clone();
    models.on_play_sample(move |id| {
        if let Some(Model::Voice(voice)) = Model::find(&id) {
            this.video.set_paused(true);
            let _ = this.sample.open(Path::new(&voice.sample_url()), 0);
        }
    });
    let this = app.clone();
    models.on_open_folder(move || {
        if let Err(error) = open_folder() {
            this.ui().global::<Models>().set_message(error.to_string().into());
        }
    });
}

impl App {
    /// Brings the list in the settings up to date.
    pub fn refresh_models(&self) {
        let ui = self.ui();
        let list = ui.global::<Models>();
        let models = if list.get_voices() { Model::speech() } else { Model::recognition() };

        let installed: Vec<_> = models.iter().filter(|model| model.is_installed()).collect();
        let bytes: u64 = installed.iter().map(|model| model.installed_size()).sum();
        list.set_summary(format!("{} installed, {} MB", installed.len(), bytes / 1_000_000).into());

        let filter = list.get_filter().trim().to_lowercase();
        let entries: Vec<_> = models
            .iter()
            .filter(|model| model.title().to_lowercase().contains(&filter))
            .map(|model| self.model_entry(*model))
            .filter(|entry| !list.get_only_installed() || entry.state != ModelState::Missing)
            .collect();

        // Replacing only what changed keeps the scroll position.
        let same_rows = entries.iter().map(|entry| entry.id.clone()).eq(self.model_entries.iter().map(|entry| entry.id));
        if same_rows {
            for (row, entry) in entries.into_iter().enumerate() {
                if self.model_entries.row_data(row).as_ref() != Some(&entry) {
                    self.model_entries.set_row_data(row, entry);
                }
            }
        } else {
            self.model_entries.set_vec(entries);
        }
    }

    fn model_entry(&self, model: Model) -> ModelEntry {
        let downloads = self.downloads.borrow();
        let download = downloads.iter().find(|download| download.model == model);
        ModelEntry {
            id: model.id().into(),
            title: model.title().into(),
            details: model.details().into(),
            state: match download {
                Some(_) => ModelState::Downloading,
                None if model.is_installed() => ModelState::Installed,
                None => ModelState::Missing,
            },
            progress: download.map_or(0.0, |download| download.progress),
            has_sample: matches!(model, Model::Voice(_)),
        }
    }

    fn show_progress(&self, model: Model, progress: f32) {
        let row = self.model_entries.iter().position(|entry| entry.id == model.id());
        if let Some(mut entry) = row.and_then(|row| self.model_entries.row_data(row)) {
            entry.progress = progress;
            self.model_entries.set_row_data(row.unwrap(), entry);
        }
    }

    /// Asks before downloading a model and everything it needs.
    pub fn download(self: &Rc<Self>, model: Model) {
        let missing = models::missing(&[model]);
        let this = self.clone();
        self.ask(&models::question(&missing), "Download", "Cancel", move |accepted| {
            if !accepted {
                this.speak_after_download.set(false);
                return;
            }
            let (sender, updates) = channel();
            thread::spawn(move || {
                let progress = |progress| sender.send(Update::Progress(progress)).ok().context("Cancelled.");
                let result = models::install(&missing, progress);
                let _ = sender.send(Update::Finished(result));
            });
            this.downloads.borrow_mut().push(Download { model, progress: 0.0, updates });
            this.ui().global::<Models>().set_message("".into());
            this.refresh_models();
        });
    }

    fn delete(self: &Rc<Self>, model: Model) {
        let this = self.clone();
        let question = format!("Delete {}? You can download it again later.", model.title());
        self.ask(&question, "Delete", "Cancel", move |accepted| {
            if accepted {
                let message = model.delete().err().map(|error| error.to_string()).unwrap_or_default();
                this.ui().global::<Models>().set_message(message.into());
                this.refresh_models();
                this.refresh_voices();
            }
        });
    }

    pub fn tick_models(self: &Rc<Self>) {
        if self.sample.take_load_error() {
            let message = "The sample could not be played. Check your internet connection.";
            self.ui().global::<Models>().set_message(message.into());
        }

        let mut results = Vec::new();
        self.downloads.borrow_mut().retain_mut(|download| {
            while let Ok(update) = download.updates.try_recv() {
                match update {
                    Update::Progress(progress) => {
                        download.progress = progress;
                        self.show_progress(download.model, progress);
                    }
                    Update::Finished(result) => {
                        results.push(result);
                        return false;
                    }
                }
            }
            true
        });
        for result in results {
            self.refresh_models();
            match result {
                Ok(()) => {
                    self.refresh_voices();
                    if self.speak_after_download.take() {
                        self.speak();
                    }
                }
                Err(error) => {
                    self.speak_after_download.set(false);
                    self.ui().global::<Models>().set_message(error.to_string().into());
                    self.show_speech(&error.to_string());
                }
            }
        }
    }
}

fn open_folder() -> Result<()> {
    let folder = data_dir()?;
    std::fs::create_dir_all(&folder)?;
    let program = match std::env::consts::OS {
        "windows" => "explorer",
        "macos" => "open",
        _ => "xdg-open",
    };
    std::process::Command::new(program).arg(folder).spawn().context("The folder could not be opened.")?;
    Ok(())
}
