use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::channel;
use std::thread;

use anyhow::{Context, Result};
use slint::{ComponentHandle, Model as _, ModelRc, SharedString, VecModel};

use crate::models::{self, Model, VOICES};
use crate::storage::data_dir;
use crate::tts::{self, Piece, Update};
use crate::{App, MainWindow, SUBTITLE_EXTENSIONS, Speech, has_extension, subtitles};

pub fn connect(ui: &MainWindow, app: &Rc<App>) {
    let speech = ui.global::<Speech>();

    let this = app.clone();
    speech.on_opened(move || {
        this.video.set_paused(true);
        this.stop_editing();
        this.refresh_voices();
    });
    let this = app.clone();
    speech.on_close(move || {
        this.speech.set_paused(true);
        this.stop_editing();
        this.ui().global::<Speech>().set_open(false);
    });

    let this = app.clone();
    speech.on_select_voice(move |index| {
        let voice = this.installed_voices.borrow().get(index as usize).copied();
        if let Some(voice) = voice {
            let ui = this.ui();
            let mut settings = ui.get_settings();
            settings.voice = voice.key.into();
            settings.speaker = 1;
            ui.set_settings(settings);
            this.refresh_voices();
        }
    });
    let this = app.clone();
    speech.on_open_text(move || {
        let this = this.clone();
        let extensions = [&["txt"], SUBTITLE_EXTENSIONS].concat();
        let dialog = this.file_dialog().add_filter("Text and subtitles", &extensions).add_filter("All files", &["*"]);
        let _ = slint::spawn_local(async move {
            if let Some(file) = dialog.pick_file().await {
                this.open_text(file.path());
            }
        });
    });
    let this = app.clone();
    speech.on_copy_subtitles(move || this.replace_text(subtitles::to_txt(this.written_subtitles())));

    let this = app.clone();
    speech.on_generate(move || this.speak());
    let this = app.clone();
    speech.on_cancel(move || {
        this.stop_speaking();
        this.show_speech("Cancelled.");
    });
    let this = app.clone();
    speech.on_toggle_play(move || this.speech.toggle_play());
    let this = app.clone();
    speech.on_seek(move |position| this.speech.seek(position as i32));

    let this = app.clone();
    speech.on_seek_subtitle(move |index| {
        let spoken = this.spoken.borrow();
        let subtitle = this.subtitles.row_data(index as usize);
        if let Some(spoken) = subtitle.and_then(|s| spoken.iter().find(|spoken| spoken.planned == s.start)) {
            this.speech.seek(spoken.start);
        }
    });

    let this = app.clone();
    speech.on_save(move |extension| {
        let this = this.clone();
        let media = this.path.borrow().clone();
        let from_subtitles = this.ui().global::<Speech>().get_from_subtitles();
        let path = if from_subtitles && media.file_stem().is_some() { media } else { "speech".into() };
        let mut dialog = this
            .file_dialog()
            .add_filter(extension.to_uppercase(), &[&extension])
            .set_file_name(path.with_extension(&extension).file_name().unwrap_or_default().to_string_lossy());
        if let Some(folder) = path.parent().filter(|folder| folder.is_dir()) {
            dialog = dialog.set_directory(folder);
        }
        let _ = slint::spawn_local(async move {
            if let Some(file) = dialog.save_file().await {
                this.save_speech(file.path());
            }
        });
    });
}

impl App {
    pub fn show_speech(&self, status: &str) {
        self.ui().global::<Speech>().set_status(status.into());
    }

    /// Lists the installed voices and keeps the chosen one, if it is still there.
    pub fn refresh_voices(&self) {
        let ui = self.ui();
        let installed: Vec<_> = VOICES.iter().filter(|voice| Model::Voice(voice).is_installed()).collect();
        let mut settings = ui.get_settings();
        let chosen = installed.iter().position(|voice| settings.voice == voice.key).unwrap_or(0);
        let speakers = installed.get(chosen).map_or(1, |voice| voice.speakers);
        if let Some(voice) = installed.get(chosen) {
            settings.voice = voice.key.into();
            settings.speaker = settings.speaker.clamp(1, speakers);
            ui.set_settings(settings);
        }

        let names: Vec<SharedString> = installed.iter().map(|voice| voice.title().into()).collect();
        let speech = ui.global::<Speech>();
        speech.set_voices(ModelRc::new(VecModel::from(names)));
        speech.set_voice_index(if installed.is_empty() { -1 } else { chosen as i32 });
        speech.set_speakers(speakers);
        self.installed_voices.replace(installed);
    }

    pub fn open_text(self: &Rc<Self>, path: &Path) {
        let text = std::fs::read(path)
            .with_context(|| format!("Could not open {}", path.display()))
            .and_then(|content| String::from_utf8(content).context("This file is not a text saved as UTF-8."));
        match text {
            Ok(text) if has_extension(path, SUBTITLE_EXTENSIONS) => {
                self.replace_text(subtitles::to_txt(subtitles::parse(&text).into_iter()));
            }
            Ok(text) => self.replace_text(text.trim_start_matches('\u{feff}').to_string()),
            Err(error) => self.show_speech(&error.to_string()),
        }
    }

    fn replace_text(self: &Rc<Self>, text: String) {
        let this = self.clone();
        let replace = move || {
            let ui = this.ui();
            let mut settings = ui.get_settings();
            settings.speech_text = text.into();
            ui.set_settings(settings);
            ui.global::<Speech>().set_from_subtitles(false);
        };
        if self.ui().get_settings().speech_text.trim().is_empty() {
            return replace();
        }
        self.ask("Replace the text you have now?", "Replace", "Cancel", move |accepted| {
            if accepted {
                replace();
            }
        });
    }

    pub fn speak(self: &Rc<Self>) {
        if let Err(error) = self.try_to_speak() {
            self.show_speech(&error.to_string());
        }
    }

    fn try_to_speak(self: &Rc<Self>) -> Result<()> {
        let ui = self.ui();
        let settings = ui.get_settings();
        let voice = VOICES.iter().find(|voice| settings.voice == voice.key).context("Choose a voice first.")?;
        if !models::missing(&[Model::Voice(voice)]).is_empty() {
            self.speak_after_download.set(true);
            self.download(Model::Voice(voice));
            return Ok(());
        }

        let from_subtitles = ui.global::<Speech>().get_from_subtitles();
        let pieces: Vec<_> = if from_subtitles {
            self.written_subtitles()
                .filter(|subtitle| subtitle.text.contains(char::is_alphanumeric))
                .map(|subtitle| Piece { text: subtitle.text.into(), start: Some(subtitle.start) })
                .collect()
        } else {
            let pieces = tts::split_text(&settings.speech_text);
            pieces.into_iter().map(|text| Piece { text, start: None }).collect()
        };
        anyhow::ensure!(!pieces.is_empty(), "There is nothing to say.");

        self.discard_speech();
        let folder = self.speech_folder.clone().context("The folder for application data cannot be written.")?;
        // mpv may still hold the previous file for a moment, so every recording gets a new name.
        let number = std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_millis();
        let output = data_dir()?.join(&folder).join(format!("{number}.wav"));
        self.speech_file.replace(output.clone());

        let (updates, receiver) = channel();
        self.speech_updates.replace(Some(receiver));
        ui.global::<Speech>().set_generating(true);
        ui.global::<Speech>().set_progress(0.0);
        self.show_speech("Generating speech…");
        tts::start(tts::Job {
            voice,
            speaker: settings.speaker - 1,
            speed: settings.speech_speed,
            pause: if from_subtitles { 0.0 } else { settings.speech_pause },
            pieces,
            folder,
            output,
            updates,
        });
        Ok(())
    }

    fn stop_speaking(&self) {
        self.speech_updates.take();
        self.ui().global::<Speech>().set_generating(false);
    }

    /// Closes the recording and removes its file.
    pub fn discard_speech(&self) {
        self.speech.close();
        self.spoken.take();
        self.ui().global::<Speech>().set_ready(false);
        let _ = std::fs::remove_file(self.speech_file.take());
    }

    pub fn tick_speech(&self) {
        let ui = self.ui();
        let speech = ui.global::<Speech>();
        if speech.get_open() {
            speech.set_playing(speech.get_ready() && self.speech.is_playing());
            let position = self.speech.position();
            speech.set_position(position as f32);
            let spoken = self.spoken.borrow();
            let current = spoken.iter().find(|spoken| (spoken.start..spoken.end).contains(&position));
            let active = current.and_then(|spoken| self.subtitles.iter().position(|s| s.start == spoken.planned));
            speech.set_active(active.map_or(-1, |index| index as i32));
            speech.set_duration(self.speech.duration() as f32);
        }

        let updates: Vec<_> =
            self.speech_updates.borrow().iter().flat_map(|receiver| receiver.try_iter()).collect();
        for update in updates {
            match update {
                Update::Progress(progress) => speech.set_progress(progress),
                Update::Finished(result) => {
                    self.stop_speaking();
                    let status = result.and_then(|spoken| {
                        let late = spoken.iter().filter(|spoken| spoken.start > spoken.planned + 1000).count();
                        self.spoken.replace(spoken);
                        self.speech.open(&self.speech_file.borrow(), 0)?;
                        self.speech.set_paused(true);
                        speech.set_ready(true);
                        Ok(match late {
                            0 => "The speech is ready.".to_string(),
                            _ => format!(
                                "The speech is ready, but {late} subtitles start more than a second late. \
                                 A higher speed helps."
                            ),
                        })
                    });
                    self.show_speech(&status.unwrap_or_else(|error| error.to_string()));
                }
            }
        }
    }

    fn save_speech(&self, target: &Path) {
        self.show_speech("Saving…");
        let (source, target) = (self.speech_file.borrow().clone(), target.to_path_buf());
        let ui = self.ui.clone();
        thread::spawn(move || {
            let status = match tts::save(&source, &target) {
                Ok(()) => format!("Saved {}", target.display()),
                Err(error) => error.to_string(),
            };
            let _ = ui.upgrade_in_event_loop(move |ui| ui.global::<Speech>().set_status(status.into()));
        });
    }
}
