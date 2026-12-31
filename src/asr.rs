use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Stdio};
use std::sync::mpsc::{Sender, channel};
use std::thread;

use anyhow::{Context, Result, anyhow, bail, ensure};
use tinyasr::{DEFAULT_BEAM, DEFAULT_CONTEXT_SCORE, Models, SAMPLE_RATE, Transcription, lid};

use crate::languages::LANGUAGES;
use crate::models::{self, Model};
use crate::subtitles::group_words;
use crate::{Subtitle, hidden_command};

pub struct Job {
    pub media: PathBuf,
    pub audio_stream: i64,
    /// Length of the file in seconds.
    pub duration: f32,
    /// Index into `LANGUAGES`, or None to detect the language.
    pub language: Option<usize>,
    pub threads: usize,
    /// Names and rare words to listen for.
    pub words: Vec<String>,
    /// Characters per line of a subtitle.
    pub line_width: usize,
    pub updates: Sender<Update>,
}

pub enum Update {
    Progress(String, f32),
    /// Asks the user before anything is downloaded.
    ConfirmDownload(String, Sender<bool>),
    Subtitles(Vec<Subtitle>),
    /// The name of the recognized language, or what went wrong.
    Finished(Result<&'static str>),
}

/// Generates subtitles on a background thread. Dropping the receiver of the updates cancels it.
pub fn start(job: Job) {
    thread::spawn(move || {
        let result = job.run();
        let _ = job.updates.send(Update::Finished(result));
    });
}

impl Job {
    fn run(&self) -> Result<&'static str> {
        let language = match self.language {
            Some(language) => language,
            None => self.detect_language()?,
        };
        let (name, code, model) = LANGUAGES[language];
        self.download_missing(&[Model::Recognition(model)])?;

        self.progress(&format!("Loading the {name} model…"), 0.0)?;
        let mut models =
            Models::load_file(Model::Recognition(model).path()?, Model::SpeechDetection.path()?)
                .map_err(damaged_model)?;
        models.set_threads(self.threads);
        let mut transcription = Transcription::new(&models, code, DEFAULT_BEAM).map_err(anyhow::Error::msg)?;
        let words: Vec<&str> = self.words.iter().map(String::as_str).collect();
        transcription.set_context_phrases(&words, DEFAULT_CONTEXT_SCORE);

        let mut audio = Audio::open(&self.media, self.audio_stream)?;
        let status = format!("Transcribing in {name}…");
        loop {
            let samples = audio.read(1)?;
            let at_end = samples.is_empty();
            if at_end {
                transcription.finish();
            } else {
                transcription.push(&samples);
            }
            while let Some(words) = transcription.next() {
                self.send(Update::Subtitles(group_words(&words, self.line_width)))?;
            }
            if at_end {
                return Ok(name);
            }
            self.progress(&status, transcription.position() / self.duration)?;
        }
    }

    /// Listens until there are 30 seconds of speech, the most tinylid uses.
    fn detect_language(&self) -> Result<usize> {
        self.download_missing(&[Model::LanguageDetection])?;
        self.progress("Detecting the language…", 0.0)?;

        let vad = fs::read(Model::SpeechDetection.path()?)?;
        let mut detector = lid::Model::from_file(Model::LanguageDetection.path()?).map_err(damaged_model)?;
        detector.set_vad(&vad).map_err(damaged_model)?;
        detector.set_threads(self.threads);

        let mut audio = Audio::open(&self.media, self.audio_stream)?;
        let mut speech = Vec::new();
        while speech.len() < 30 * SAMPLE_RATE as usize {
            let samples = audio.read(30)?;
            if samples.is_empty() {
                break;
            }
            speech.extend(detector.speech(&samples).unwrap_or_default());
            self.progress("Detecting the language…", 0.0)?;
        }

        let codes: Vec<&str> = LANGUAGES.iter().map(|(_, code, _)| *code).collect();
        let (code, _) = detector.detect(&speech, &codes).context("No speech was found in this file.")?;
        codes.iter().position(|c| *c == code).context("The detected language is not supported.")
    }

    fn download_missing(&self, models: &[Model]) -> Result<()> {
        let missing = models::missing(models);
        if missing.is_empty() {
            return Ok(());
        }
        let (answer, answered) = channel();
        self.send(Update::ConfirmDownload(models::question(&missing), answer))?;
        ensure!(answered.recv() == Ok(true), "Subtitles need the model file, so nothing was generated.");
        models::install(&missing, |progress| self.progress("Downloading the model…", progress))
    }

    fn progress(&self, status: &str, progress: f32) -> Result<()> {
        self.send(Update::Progress(status.to_string(), progress))
    }

    fn send(&self, update: Update) -> Result<()> {
        self.updates.send(update).ok().context("Cancelled.")
    }
}

fn damaged_model(error: &str) -> anyhow::Error {
    anyhow!("A model is damaged ({error}). Delete it under Settings, Models, and download it again.")
}

/// The audio of a file as FFmpeg decodes it, in the format tinyasr expects.
struct Audio {
    ffmpeg: Child,
    output: ChildStdout,
}

impl Audio {
    fn open(media: &Path, stream: i64) -> Result<Self> {
        let mut command = hidden_command("ffmpeg");
        command.args(["-nostdin", "-v", "quiet", "-i"]).arg(media);
        command.args(["-map", &format!("0:{stream}")]);
        // Fills gaps and a late start with silence, which keeps the timestamps right.
        command.args(["-af", "aresample=async=1:first_pts=0"]);
        command.args(["-ac", "1", "-ar", &SAMPLE_RATE.to_string(), "-f", "f32le", "-"]);
        command.stdout(Stdio::piped()).stderr(Stdio::null());

        let mut ffmpeg = command.spawn().context("FFmpeg was not found. Install it and restart the application.")?;
        let output = ffmpeg.stdout.take().unwrap();
        Ok(Self { ffmpeg, output })
    }

    /// Reads up to `seconds` of audio; nothing is left when the result is empty.
    fn read(&mut self, seconds: u32) -> Result<Vec<f32>> {
        let mut bytes = Vec::new();
        self.output.by_ref().take(u64::from(seconds * SAMPLE_RATE * 4)).read_to_end(&mut bytes)?;
        if bytes.is_empty() && !self.ffmpeg.wait()?.success() {
            bail!("FFmpeg could not read the audio of this file.");
        }
        Ok(bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        let _ = self.ffmpeg.kill();
        let _ = self.ffmpeg.wait();
    }
}
