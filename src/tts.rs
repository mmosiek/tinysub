use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::mpsc::Sender;
use std::thread;

use anyhow::{Context, Result, ensure};

use crate::{ffmpeg, hidden_command};
use crate::models::{Model, Voice};
use crate::storage::data_dir;

/// Longer paragraphs are divided, so that the progress keeps moving.
const PIECE_LENGTH: usize = 300;

pub struct Job {
    pub voice: &'static Voice,
    pub speaker: i32,
    pub speed: f32,
    /// Silence after each sentence, in seconds.
    pub pause: f32,
    pub pieces: Vec<Piece>,
    /// Folder for temporary files inside the data folder.
    pub folder: String,
    pub output: PathBuf,
    pub updates: Sender<Update>,
}

pub struct Piece {
    pub text: String,
    /// When to begin speaking, in milliseconds. Otherwise right after the previous piece.
    pub start: Option<i32>,
}

pub enum Update {
    Progress(f32),
    /// When each subtitle is heard, or what went wrong.
    Finished(Result<Vec<Spoken>>),
}

/// Times in milliseconds.
pub struct Spoken {
    /// When the subtitle should begin. It can be spoken later, if the one before took too long.
    pub planned: i32,
    pub start: i32,
    pub end: i32,
}

/// Speaks on a background thread. Dropping the receiver of the updates cancels it.
pub fn start(job: Job) {
    thread::spawn(move || {
        let result = job.run();
        let _ = job.updates.send(Update::Finished(result));
    });
}

impl Job {
    fn run(&self) -> Result<Vec<Spoken>> {
        let mut piper = Piper::start(self)?;
        let mut output: Option<WavFile> = None;
        let total: usize = self.pieces.iter().map(|piece| piece.text.len()).sum();
        let mut done = 0;
        let mut spoken = Vec::new();
        for piece in &self.pieces {
            self.updates.send(Update::Progress(done as f32 / total as f32)).ok().context("Cancelled.")?;
            let (rate, samples) = piper.speak(&piece.text)?;
            let output = match &mut output {
                Some(output) => output,
                None => output.insert(WavFile::create(&self.output, rate)?),
            };
            if let Some(start) = piece.start {
                output.continue_at(start)?;
            }
            let start = output.position();
            output.write(&samples)?;
            if let Some(planned) = piece.start {
                spoken.push(Spoken { planned, start, end: output.position() });
            }
            done += piece.text.len();
        }
        output.context("There is nothing to say.")?.finish()?;
        Ok(spoken)
    }
}

/// A running Piper, which answers every line of JSON with a WAV file.
struct Piper {
    process: Child,
    answers: BufReader<std::process::ChildStdout>,
    data: PathBuf,
    file: String,
}

impl Piper {
    fn start(job: &Job) -> Result<Self> {
        // All paths are relative, because Piper on Windows misreads user names with special characters.
        let data = data_dir()?;
        let mut command = hidden_command(Model::Piper.path()?);
        command.current_dir(&data).args(["--quiet", "--json-input", "--model", &job.voice.file()]);
        command.args(["--speaker", &job.speaker.to_string()]);
        command.args(["--length_scale", &(1.0 / job.speed).to_string()]);
        command.args(["--sentence_silence", &job.pause.to_string()]);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut process = command.spawn().context("Piper could not be started.")?;
        let answers = BufReader::new(process.stdout.take().unwrap());
        Ok(Self { process, answers, data, file: format!("{}/piece.wav", job.folder) })
    }

    /// Returns the sample rate and the samples, 16 bits each.
    fn speak(&mut self, text: &str) -> Result<(u32, Vec<u8>)> {
        const FAILED: &str = "Piper stopped unexpectedly. Try to delete the voice and download it again.";
        let line = serde_json::json!({ "text": text, "output_file": self.file });
        writeln!(self.process.stdin.as_mut().unwrap(), "{line}").context(FAILED)?;
        let mut answer = String::new();
        ensure!(self.answers.read_line(&mut answer).context(FAILED)? > 0, FAILED);

        let mut wav = fs::read(self.data.join(&self.file)).context(FAILED)?;
        ensure!(wav.len() >= 44, FAILED);
        let rate = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
        Ok((rate, wav.split_off(44)))
    }
}

impl Drop for Piper {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = fs::remove_file(self.data.join(&self.file));
    }
}

/// Mono with 16 bits per sample, written piece by piece because speech can be hours long.
struct WavFile {
    file: BufWriter<File>,
    rate: u32,
    /// Bytes of audio so far.
    length: u32,
}

impl WavFile {
    fn create(path: &Path, rate: u32) -> Result<Self> {
        let mut wav = Self { file: BufWriter::new(File::create(path)?), rate, length: 0 };
        wav.write_header()?;
        Ok(wav)
    }

    fn write_header(&mut self) -> Result<()> {
        let file = &mut self.file;
        file.write_all(b"RIFF")?;
        file.write_all(&(36 + self.length).to_le_bytes())?;
        file.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x01\0")?;
        file.write_all(&self.rate.to_le_bytes())?;
        file.write_all(&(2 * self.rate).to_le_bytes())?;
        file.write_all(b"\x02\0\x10\0data")?;
        Ok(file.write_all(&self.length.to_le_bytes())?)
    }

    fn write(&mut self, samples: &[u8]) -> Result<()> {
        let length = self.length.checked_add(samples.len() as u32).context("The speech is too long for one file.")?;
        self.file.write_all(samples).context("The speech could not be saved.")?;
        self.length = length;
        Ok(())
    }

    /// In milliseconds.
    fn position(&self) -> i32 {
        (u64::from(self.length) * 500 / u64::from(self.rate)) as i32
    }

    /// Adds silence up to a time in milliseconds, unless it is already over.
    fn continue_at(&mut self, time: i32) -> Result<()> {
        let target = 2 * (time as u64 * u64::from(self.rate) / 1000);
        let mut gap = target.saturating_sub(self.length.into());
        while gap > 0 {
            let count = gap.min(1 << 16);
            self.write(&vec![0; count as usize])?;
            gap -= count;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        self.file.rewind()?;
        self.write_header()?;
        Ok(self.file.flush()?)
    }
}

/// Divides a text into paragraphs, and long paragraphs after sentences.
pub fn split_text(text: &str) -> Vec<String> {
    let mut pieces = Vec::new();
    for paragraph in text.lines() {
        let mut piece = String::new();
        for word in paragraph.split_whitespace() {
            if !piece.is_empty() {
                piece.push(' ');
            }
            piece.push_str(word);
            if piece.len() > PIECE_LENGTH && word.ends_with(['.', '!', '?', '…', '。', '！', '？', '।']) {
                pieces.push(std::mem::take(&mut piece));
            }
        }
        pieces.push(piece);
    }
    // Piper has nothing to say for a line of dashes.
    pieces.retain(|piece| piece.contains(char::is_alphanumeric));
    pieces
}

/// Copies the speech, or converts it to the format of the new file's extension.
pub fn save(speech: &Path, target: &Path) -> Result<()> {
    if target.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("wav")) {
        fs::copy(speech, target).with_context(|| format!("Could not save {}", target.display()))?;
        return Ok(());
    }
    let mut command = ffmpeg();
    command.args(["-nostdin", "-v", "quiet", "-y", "-i"]).arg(speech).args(["-q:a", "2"]).arg(target);
    let status = command.status().context("FFmpeg was not found. Install it and restart the application.")?;
    ensure!(status.success(), "Could not save {}", target.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;
    use crate::models::{self, VOICES};
    use crate::asr;

    /// Speaks a text with Piper, converts it with FFmpeg and has tinyasr recognize it.
    /// Downloads about 125 MB into the folder in TINYSUB_DATA.
    #[test]
    #[ignore = "downloads models"]
    fn speech_is_understood() {
        assert!(std::env::var_os("TINYSUB_DATA").is_some(), "set TINYSUB_DATA to a folder for the models");
        let voice = VOICES.iter().find(|voice| voice.key == "pl_PL-gosia-medium").unwrap();
        models::install(&models::missing(&[Model::Voice(voice)]), |_| Ok(())).unwrap();
        let folder = data_dir().unwrap().join("test");
        fs::create_dir_all(&folder).unwrap();

        let (updates, _receiver) = channel();
        let piece = |text: &str, start| Piece { text: text.into(), start: Some(start) };
        let job = Job {
            voice,
            speaker: 0,
            speed: 1.0,
            pause: 0.0,
            pieces: vec![piece("Dzień dobry, nazywam się Gosia.", 1000), piece("Jutro rano pojedziemy nad morze.", 5000)],
            folder: "test".into(),
            output: folder.join("speech.wav"),
            updates,
        };
        let spoken = job.run().unwrap();
        assert_eq!((spoken[0].start, spoken[1].start), (1000, 5000));
        let media = folder.join("speech.mp3");
        save(&job.output, &media).unwrap();

        let (updates, receiver) = channel();
        asr::start(asr::Job {
            media,
            audio_stream: 0,
            duration: 8.0,
            language: None,
            threads: 2,
            words: Vec::new(),
            line_width: 42,
            updates,
        });
        let mut subtitles = Vec::new();
        let language = loop {
            match receiver.recv().unwrap() {
                asr::Update::Progress(..) => {}
                asr::Update::ConfirmDownload(_, answer) => answer.send(true).unwrap(),
                asr::Update::Subtitles(more) => subtitles.extend(more),
                asr::Update::Finished(result) => break result.unwrap(),
            }
        };
        assert_eq!(language, "Polish");
        // Piper never says a text twice in the same way, so a word may be misheard.
        let text = subtitles.iter().map(|subtitle| subtitle.text.to_lowercase()).collect::<Vec<_>>().join(" ");
        let expected = ["dzień", "dobry", "nazywam", "się", "gosia", "jutro", "rano", "pojedziemy", "nad", "morze"];
        let found = expected.iter().filter(|word| text.contains(**word)).count();
        assert!(found >= 8, "{text}");
        let second = subtitles.last().unwrap();
        assert!(second.text.contains("morze") && (second.start - 5000).abs() < 700, "{second:?}");
    }

    #[test]
    fn splits_paragraphs_and_long_text() {
        assert_eq!(split_text("One  line.\r\n\n---\nTwo"), ["One line.", "Two"]);
        let long = "This is a sentence. ".repeat(40);
        let pieces = split_text(&long);
        assert!(pieces.len() > 1 && pieces.iter().all(|piece| piece.ends_with('.')));
        assert_eq!(pieces.join(" "), long.trim());
    }

    #[test]
    fn keeps_the_times_of_subtitles() {
        let path = tempfile::NamedTempFile::new().unwrap();
        let mut wav = WavFile::create(path.path(), 1000).unwrap();
        wav.continue_at(500).unwrap();
        assert_eq!(wav.position(), 500);
        wav.write(&[1; 6000]).unwrap();
        wav.continue_at(1000).unwrap();
        assert_eq!(wav.position(), 3500);
        wav.finish().unwrap();
        let content = fs::read(path.path()).unwrap();
        assert_eq!(content.len(), 44 + 1000 + 6000);
        assert_eq!(content[40..44], 7000_u32.to_le_bytes());
    }
}
