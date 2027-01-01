#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod asr;
mod languages;
mod models;
mod models_view;
mod speech_view;
mod storage;
mod subtitles;
mod tts;
mod video;

use std::cell::{Cell, RefCell};
use std::env::consts::EXE_SUFFIX;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use rfd::AsyncFileDialog;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use slint::{CloseRequestResponse, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};

use asr::{Job, Update};
use languages::LANGUAGES;
use models::Voice;
use models_view::Download;
use storage::{Backup, BackupFile};
use tts::Spoken;
use video::Player;

slint::include_modules!();

const MEDIA_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "webm", "mov", "avi", "m4v", "mpg", "mpeg", "ts", "m2ts", "wmv", "flv", "ogv", "3gp", "mp3", "wav",
    "m4a", "aac", "flac", "ogg", "opus", "wma", "aiff", "mka",
];
const SUBTITLE_EXTENSIONS: &[&str] = &["srt", "vtt"];
/// How long an added subtitle is shown, in milliseconds.
const NEW_SUBTITLE_LENGTH: i32 = 2000;
const SAVE_INTERVAL: Duration = Duration::from_secs(2);

struct App {
    ui: Weak<MainWindow>,
    video: Player,
    path: RefCell<PathBuf>,
    speech: Player,
    /// Plays the samples of voices that are not installed.
    sample: Player,
    subtitles: Rc<VecModel<Subtitle>>,
    /// Updates of the running generation. Dropping them cancels it.
    updates: RefCell<Option<Receiver<Update>>>,
    /// What to do with the answer to the question on screen.
    prompt: RefCell<Option<Box<dyn FnOnce(bool)>>>,
    settings: RefCell<Settings>,
    backup: Option<BackupFile>,
    /// The subtitles have changes that were not exported.
    unsaved: Cell<bool>,
    backup_outdated: Cell<bool>,
    settings_outdated: Cell<bool>,
    last_save: Cell<Instant>,
    model_entries: Rc<VecModel<ModelEntry>>,
    downloads: RefCell<Vec<Download>>,
    installed_voices: RefCell<Vec<&'static Voice>>,
    speech_updates: RefCell<Option<Receiver<tts::Update>>>,
    /// For generated speech, inside the data folder.
    speech_folder: Option<String>,
    speech_file: RefCell<PathBuf>,
    /// When each subtitle is heard in the recording.
    spoken: RefCell<Vec<Spoken>>,
    speak_after_download: Cell<bool>,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("TinySub could not start: {error:#}");
        // There is no console on Windows, where a missing graphics driver would otherwise go unexplained.
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("TinySub could not start")
            .set_description(format!("{error:#}"))
            .show();
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let ui = MainWindow::new()?;
    ui.global::<Format>().on_time(|milliseconds| subtitles::format_time(milliseconds).into());

    let names = LANGUAGES.iter().map(|(name, ..)| SharedString::from(*name));
    let languages: Vec<_> = std::iter::once("Detect language".into()).chain(names).collect();
    ui.set_languages(ModelRc::new(VecModel::from(languages)));

    let automatic = format!("Automatic ({})", automatic_threads()).into();
    let threads: Vec<SharedString> =
        std::iter::once(automatic).chain((1..=cores()).map(|n| n.to_string().into())).collect();
    ui.set_thread_choices(ModelRc::new(VecModel::from(threads)));

    let backup = BackupFile::claim().ok();
    let speech_folder = backup.as_ref().and_then(|backup| backup.speech_folder().ok());
    let app = Rc::new(App {
        ui: ui.as_weak(),
        video: Player::with_picture(&ui)?,
        path: RefCell::default(),
        speech: Player::audio_only()?,
        sample: Player::audio_only()?,
        subtitles: Rc::default(),
        updates: RefCell::default(),
        prompt: RefCell::default(),
        settings: RefCell::default(),
        backup,
        unsaved: Cell::default(),
        backup_outdated: Cell::default(),
        settings_outdated: Cell::default(),
        last_save: Cell::new(Instant::now()),
        model_entries: Rc::default(),
        downloads: RefCell::default(),
        installed_voices: RefCell::default(),
        speech_updates: RefCell::default(),
        speech_folder,
        speech_file: RefCell::default(),
        spoken: RefCell::default(),
        speak_after_download: Cell::default(),
    });
    let settings = storage::load_settings();
    ui.set_settings(settings.clone());
    app.apply_settings(settings);
    app.settings_outdated.set(false);
    ui.set_subtitles(ModelRc::from(app.subtitles.clone()));
    connect(&ui, &app);
    models_view::connect(&ui, &app);
    speech_view::connect(&ui, &app);

    let timer = Timer::default();
    let ticking = app.clone();
    timer.start(TimerMode::Repeated, Duration::from_millis(40), move || ticking.tick());

    ui.run()?;
    app.save();
    app.discard_speech();
    Ok(())
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// More threads than this hardly make tinyasr faster.
fn automatic_threads() -> usize {
    cores().min(4)
}

/// Keeps Windows from opening a console window for the program.
fn hidden_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = &mut command;
    command
}

/// The copy next to the program, or else the installed one.
fn ffmpeg() -> Command {
    let bundled = std::env::current_exe().map(|exe| exe.with_file_name(format!("ffmpeg{EXE_SUFFIX}")));
    hidden_command(bundled.ok().filter(|path| path.exists()).unwrap_or("ffmpeg".into()))
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension().is_some_and(|found| extensions.iter().any(|extension| found.eq_ignore_ascii_case(extension)))
}

fn connect(ui: &MainWindow, app: &Rc<App>) {
    // mpv plays without a picture when a file is opened before there is somewhere to draw it.
    let this = app.clone();
    ui.on_video_output_ready(move || this.begin());

    let this = app.clone();
    ui.window().on_winit_window_event(move |_, event| {
        if let WindowEvent::DroppedFile(path) = event {
            let ui = this.ui();
            if !ui.get_prompt_message().is_empty() || ui.get_settings_open() {
                return EventResult::Propagate;
            }
            if ui.global::<Speech>().get_open() {
                this.open_text(path);
            } else {
                this.open(path.clone());
            }
        }
        EventResult::Propagate
    });

    let this = app.clone();
    ui.window().on_close_requested(move || {
        let settings = this.settings.borrow();
        if !settings.confirm_close || !this.unsaved.get() {
            return CloseRequestResponse::HideWindow;
        }
        let consequence = if settings.backup && this.backup.is_some() {
            "A backup is kept, and you can restore it when you start the program again."
        } else {
            "They will be lost."
        };
        let question = format!("Close the program? The subtitles have not been exported. {consequence}");
        let ui = this.ui();
        this.ask(&question, "Close", "Cancel", move |accepted| {
            if accepted {
                let _ = ui.hide();
            }
        });
        CloseRequestResponse::KeepWindowShown
    });

    let this = app.clone();
    ui.on_open_file(move || {
        let this = this.clone();
        let dialog = this
            .file_dialog()
            .add_filter("Video, audio and subtitles", &[MEDIA_EXTENSIONS, SUBTITLE_EXTENSIONS].concat())
            .add_filter("All files", &["*"]);
        let _ = slint::spawn_local(async move {
            if let Some(file) = dialog.pick_file().await {
                this.open(file.path().to_path_buf());
            }
        });
    });

    let this = app.clone();
    ui.on_export(move |extension| {
        let this = this.clone();
        let path = this.path.borrow().with_extension(&extension);
        let dialog = this
            .file_dialog()
            .add_filter(extension.to_uppercase(), &[&extension])
            .set_directory(path.parent().unwrap_or(&path))
            .set_file_name(path.file_name().unwrap_or_default().to_string_lossy());
        let _ = slint::spawn_local(async move {
            if let Some(file) = dialog.save_file().await {
                this.export(file.path().to_path_buf(), &extension);
            }
        });
    });

    let this = app.clone();
    ui.on_toggle_play(move || this.video.toggle_play());
    let this = app.clone();
    ui.on_seek(move |position| this.video.seek(position as i32));
    let this = app.clone();
    ui.on_skip(move |offset| this.video.seek((this.video.position() + offset as i32).max(0)));
    let this = app.clone();
    ui.on_set_speed(move |speed| this.video.set_speed(speed.trim_end_matches('x').parse().unwrap_or(1.0)));

    let this = app.clone();
    ui.on_toggle_mute(move || this.video.toggle_mute());

    let this = app.clone();
    ui.on_generate(move || {
        this.replace_subtitles(|app| {
            if let Err(error) = app.generate() {
                app.show(&error.to_string());
            }
        });
    });
    let this = app.clone();
    ui.on_cancel_generation(move || {
        this.stop_generating();
        this.show("Cancelled.");
    });
    let this = app.clone();
    ui.on_answer_prompt(move |accepted| {
        this.ui().set_prompt_message("".into());
        let action = this.prompt.take();
        if let Some(action) = action {
            action(accepted);
        }
    });

    let this = app.clone();
    ui.on_add_subtitle(move || this.add_subtitle());
    let this = app.clone();
    ui.on_edit_subtitle(move |index| this.edit_subtitle(index as usize));
    let this = app.clone();
    ui.on_cancel_edit(move || this.stop_editing());
    let this = app.clone();
    ui.on_save_subtitle(move |index, start, end, text| {
        match this.save_subtitle(index as usize, &start, &end, &text) {
            Ok(()) => {
                this.show("");
                let outdated = !this.spoken.borrow().is_empty();
                this.show_speech(if outdated { "Generate the speech again to hear your changes." } else { "" });
            }
            Err(error) => {
                this.show(&error.to_string());
                this.show_speech(&error.to_string());
            }
        }
    });
}

impl App {
    fn ui(&self) -> MainWindow {
        self.ui.unwrap()
    }

    fn show(&self, status: &str) {
        self.ui().set_status(status.into());
    }

    fn file_dialog(&self) -> AsyncFileDialog {
        AsyncFileDialog::new().set_parent(&self.ui().window().window_handle())
    }

    fn ask(&self, question: &str, accept: &str, reject: &str, action: impl FnOnce(bool) + 'static) {
        // A question that gets replaced stays unanswered, so that nothing is discarded by accident.
        self.prompt.replace(Some(Box::new(action)));
        let ui = self.ui();
        ui.set_prompt_accept(accept.into());
        ui.set_prompt_reject(reject.into());
        ui.set_prompt_message(question.into());
    }

    /// Runs an action that replaces the subtitles, after asking if there is something to lose.
    fn replace_subtitles(self: &Rc<Self>, action: impl FnOnce(&Self) + 'static) {
        if !self.unsaved.get() {
            return action(self);
        }
        let this = self.clone();
        let question = "The current subtitles have not been exported. Continue and replace them?";
        self.ask(question, "Replace", "Cancel", move |accepted| {
            if accepted {
                action(&this);
            }
        });
    }

    /// Offers the backup of the last run, or opens the file from the command line.
    fn begin(self: &Rc<Self>) {
        if self.backup.is_none() {
            self.show("Backups are off, because the folder for application data cannot be written.");
        }
        let argument = std::env::args_os().nth(1).map(PathBuf::from);
        let backup = self.backup.as_ref().filter(|_| self.settings.borrow().backup).and_then(BackupFile::load);
        let Some(backup) = backup else {
            return argument.into_iter().for_each(|path| self.open(path));
        };

        let name = backup.media.file_name().unwrap_or_default().to_string_lossy();
        let question = format!(
            "The program was closed before {} subtitles were exported. Restore them?\n\n{name}",
            backup.subtitles.len()
        );
        let this = self.clone();
        self.ask(&question, "Restore", "Discard", move |accepted| {
            if accepted {
                this.restore(backup);
            } else {
                this.forget_changes();
                argument.into_iter().for_each(|path| this.open(path));
            }
        });
    }

    fn restore(&self, backup: Backup) {
        if !backup.media.as_os_str().is_empty() {
            self.open_media(backup.media, backup.position);
            self.video.set_paused(true);
        }
        self.subtitles.set_vec(backup.subtitles);
        self.mark_changed();
        self.show(&format!("Restored {} subtitles.", self.subtitles.row_count()));
    }

    fn open(self: &Rc<Self>, path: PathBuf) {
        if has_extension(&path, SUBTITLE_EXTENSIONS) {
            self.replace_subtitles(move |app| {
                if let Err(error) = app.open_subtitles(&path) {
                    app.show(&error.to_string());
                }
            });
        } else if self.path.borrow().as_os_str().is_empty() {
            // Subtitles that were opened first belong to this file.
            self.open_media(path, 0);
        } else {
            self.replace_subtitles(move |app| {
                app.clear_subtitles();
                app.open_media(path, 0);
            });
        }
    }

    fn open_media(&self, path: PathBuf, position: i32) {
        self.stop_generating();
        let result = self.video.open(&path, position);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        self.ui().set_has_media(result.is_ok());
        self.ui().set_media_name(name.as_ref().into());
        match result {
            Ok(()) => self.show(&name),
            Err(error) => self.show(&error.to_string()),
        }
        self.path.replace(path);
    }

    fn open_subtitles(&self, path: &Path) -> Result<()> {
        let content = std::fs::read(path).with_context(|| format!("Could not open {}", path.display()))?;
        let content = String::from_utf8(content).context("This subtitle file is not saved as UTF-8.")?;
        let subtitles = subtitles::parse(&content);
        ensure!(!subtitles.is_empty(), "No subtitles were found in this file.");

        self.stop_generating();
        self.clear_subtitles();
        self.show(&format!("Opened {} subtitles.", subtitles.len()));
        self.subtitles.set_vec(subtitles);
        Ok(())
    }

    fn generate(&self) -> Result<()> {
        let audio_stream = self.video.audio_stream().context("This file has no audio track.")?;
        self.clear_subtitles();
        let (updates, receiver) = channel();
        self.updates.replace(Some(receiver));
        self.ui().set_generating(true);

        let settings = self.settings.borrow();
        let words = settings.words.split(',').map(|word| word.trim().to_string());
        asr::start(Job {
            media: self.path.borrow().clone(),
            audio_stream,
            duration: self.video.duration().max(1) as f32 / 1000.0,
            // The first choice is "Detect language".
            language: usize::try_from(settings.language - 1).ok(),
            threads: if settings.threads > 0 { settings.threads as usize } else { automatic_threads() },
            words: words.filter(|word| !word.is_empty()).collect(),
            line_width: settings.line_width as usize,
            updates,
        });
        Ok(())
    }

    fn stop_generating(&self) {
        self.updates.take();
        self.ui().set_generating(false);
    }

    fn clear_subtitles(&self) {
        self.ui().set_editing(-1);
        self.ui().set_active(-1);
        self.subtitles.clear();
        self.forget_changes();
    }

    fn mark_changed(&self) {
        self.unsaved.set(true);
        self.backup_outdated.set(true);
    }

    fn forget_changes(&self) {
        self.unsaved.set(false);
        self.backup_outdated.set(false);
        if let Some(backup) = &self.backup {
            backup.remove();
        }
    }

    fn apply_settings(&self, settings: Settings) {
        for player in [&self.video, &self.speech, &self.sample] {
            player.set_volume(settings.volume);
        }
        let previous = self.settings.replace(settings.clone());
        if previous.gpu_video != settings.gpu_video {
            self.video.use_gpu(settings.gpu_video);
        }
        if previous.backup != settings.backup {
            self.backup_outdated.set(self.unsaved.get());
            if let Some(backup) = self.backup.as_ref().filter(|_| !settings.backup) {
                backup.remove();
            }
        }
        self.settings_outdated.set(true);
    }

    /// Writes the settings and the backup if they changed.
    fn save(&self) {
        self.last_save.set(Instant::now());
        let settings = self.settings.borrow();
        if self.settings_outdated.take()
            && let Err(error) = storage::save_settings(&settings)
        {
            self.show(&format!("The settings could not be saved: {error}"));
        }

        if let Some(backup) = self.backup.as_ref().filter(|_| settings.backup)
            && self.backup_outdated.take()
        {
            let content = Backup {
                media: self.path.borrow().clone(),
                position: self.video.position(),
                subtitles: self.written_subtitles().collect(),
            };
            if let Err(error) = backup.save(&content) {
                self.show(&format!("The backup could not be saved: {error}"));
            }
        }
    }

    /// Brings the window up to date with the player and the running generation.
    fn tick(self: &Rc<Self>) {
        let ui = self.ui();
        if self.video.take_load_error() {
            self.stop_generating();
            ui.set_has_media(false);
            self.show("This file could not be played.");
        }

        let position = self.video.position();
        ui.set_position(position as f32);
        ui.set_duration(self.video.duration() as f32);
        ui.set_playing(self.video.is_playing());
        ui.set_muted(self.video.is_muted());
        ui.set_has_picture(self.video.has_picture());
        let active = self.subtitles.iter().position(|s| (s.start..s.end).contains(&position));
        ui.set_active(active.map_or(-1, |index| index as i32));

        let updates: Vec<_> = self.updates.borrow().iter().flat_map(|receiver| receiver.try_iter()).collect();
        for update in updates {
            self.apply(&ui, update);
        }

        self.tick_models();
        self.tick_speech();

        let settings = ui.get_settings();
        if settings != *self.settings.borrow() {
            self.apply_settings(settings);
        }
        if self.last_save.get().elapsed() > SAVE_INTERVAL {
            self.save();
        }
    }

    fn apply(&self, ui: &MainWindow, update: Update) {
        match update {
            Update::Progress(status, progress) => {
                ui.set_status(status.into());
                ui.set_progress(progress);
            }
            Update::ConfirmDownload(question, answer) => {
                self.ask(&question, "Download", "Cancel", move |accepted| {
                    let _ = answer.send(accepted);
                });
            }
            Update::Subtitles(subtitles) => self.append(subtitles),
            Update::Finished(result) => {
                self.stop_generating();
                self.refresh_models();
                self.show(&match result {
                    Ok(_) if self.subtitles.row_count() == 0 => "No speech was found in this file.".to_string(),
                    Ok(language) => format!("{} subtitles in {language}.", self.subtitles.row_count()),
                    Err(error) => error.to_string(),
                });
            }
        }
    }

    fn append(&self, subtitles: Vec<Subtitle>) {
        let last = self.subtitles.row_count().wrapping_sub(1);
        if let (Some(mut previous), Some(next)) = (self.subtitles.row_data(last), subtitles.first()) {
            previous.end = previous.end.min(next.start);
            self.subtitles.set_row_data(last, previous);
        }
        self.subtitles.extend(subtitles);
        self.mark_changed();
    }

    fn add_subtitle(&self) {
        self.video.set_paused(true);
        self.stop_editing();
        let start = self.video.position();
        let place = self.subtitles.iter().take_while(|s| s.start <= start).count();
        let next_start = self.subtitles.row_data(place).map_or(i32::MAX, |next| next.start);
        let end = (start + NEW_SUBTITLE_LENGTH).min(next_start);
        self.subtitles.insert(place, Subtitle { start, end, text: "".into() });
        self.ui().set_editing(place as i32);
    }

    fn edit_subtitle(&self, index: usize) {
        let subtitle = self.subtitles.row_data(index);
        self.stop_editing();
        if let Some(index) = self.subtitles.iter().position(|s| Some(s) == subtitle) {
            self.ui().set_editing(index as i32);
        }
    }

    /// Also removes an added subtitle that was never given a text.
    fn stop_editing(&self) {
        self.ui().set_editing(-1);
        let blank = self.subtitles.iter().position(|subtitle| subtitle.text.is_empty());
        if let Some(index) = blank {
            self.subtitles.remove(index);
        }
    }

    /// Without the one that is just being added.
    fn written_subtitles(&self) -> impl Iterator<Item = Subtitle> {
        self.subtitles.iter().filter(|subtitle| !subtitle.text.is_empty())
    }

    fn save_subtitle(&self, index: usize, start: &str, end: &str, text: &str) -> Result<()> {
        let start = subtitles::parse_time(start).context("The start time should look like 00:01:23.456.")?;
        let end = subtitles::parse_time(end).context("The end time should look like 00:01:23.456.")?;
        ensure!(start < end, "A subtitle has to end after it starts.");

        self.ui().set_editing(-1);
        self.subtitles.remove(index);
        // Pasted line breaks would end a subtitle early in the exported files.
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        // Saving an empty text deletes the subtitle.
        if !text.is_empty() {
            let place = self.subtitles.iter().take_while(|s| s.start <= start).count();
            self.subtitles.insert(place, Subtitle { start, end, text: text.into() });
        }
        self.mark_changed();
        Ok(())
    }

    fn export(&self, path: PathBuf, format: &str) {
        let subtitles = self.written_subtitles();
        let line_width = self.settings.borrow().line_width as usize;
        let content = match format {
            "srt" => subtitles::to_srt(subtitles, line_width),
            "vtt" => subtitles::to_vtt(subtitles, line_width),
            _ => subtitles::to_txt(subtitles),
        };
        match std::fs::write(&path, content) {
            Ok(()) => {
                // Text has no times, so it does not replace the subtitles.
                if format != "txt" {
                    self.forget_changes();
                }
                self.show(&format!("Saved {}", path.display()));
            }
            Err(error) => self.show(&format!("Could not save {}: {error}", path.display())),
        }
    }
}
