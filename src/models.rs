use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::languages::{LANGUAGES, MODELS};
use crate::storage::data_dir;

/// Models from the same tinyasr commit as the sources in vendor/tinyasr.
const TINYASR_URL: &str =
    "https://raw.githubusercontent.com/dkaraush/tinyasr/c2e03f26442ab2e4b9e14c3919a85eede2f86d84/models";
/// The official Piper for macOS is broken, so the application brings its own.
const PIPER_IS_BUNDLED: bool = cfg!(target_os = "macos");
/// Later voices are made for the Python version of Piper, and the program below cannot load them.
const VOICES_URL: &str =
    "https://huggingface.co/rhasspy/piper-voices/resolve/93a0678db921e427aa50af997e714d662d1fae69";
const PIPER_URL: &str = "https://github.com/rhasspy/piper/releases/download/2023.11.14-2";

// Archive, size and SHA-256.
#[cfg(windows)]
const PIPER: (&str, u64, &str) = (
    "piper_windows_amd64.zip",
    22_477_236,
    "f3c58906402b24f3a96d92145f58acba6d86c9b5db896d207f78dc80811efcea",
);
#[cfg(target_os = "macos")]
const PIPER: (&str, u64, &str) = ("", 0, "");
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const PIPER: (&str, u64, &str) = (
    "piper_linux_x86_64.tar.gz",
    26_460_462,
    "a50cb45f355b7af1f6d758c1b360717877ba0a398cc8cbe6d2a7a3a26e225992",
);
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const PIPER: (&str, u64, &str) = (
    "piper_linux_aarch64.tar.gz",
    26_004_717,
    "fea0fd2d87c54dbc7078d0f878289f404bd4d6eea6e7444a77835d1537ab88eb",
);

pub static VOICES: LazyLock<Vec<Voice>> =
    LazyLock::new(|| include_str!("voices.tsv").lines().map(Voice::parse).collect());

#[derive(PartialEq)]
pub struct Voice {
    pub key: &'static str,
    pub language: &'static str,
    country: &'static str,
    name: &'static str,
    quality: &'static str,
    pub speakers: i32,
    folder: &'static str,
    size: u64,
    sha256: &'static str,
}

impl Voice {
    fn parse(line: &'static str) -> Self {
        let mut columns = line.split('\t');
        let mut next = || columns.next().unwrap();
        Self {
            key: next(),
            language: next(),
            country: next(),
            name: next(),
            quality: next(),
            speakers: next().parse().unwrap(),
            folder: next(),
            size: next().parse().unwrap(),
            sha256: next(),
        }
    }

    pub fn title(&self) -> String {
        format!("{} ({}), {}", self.language, self.country, self.name.replace('_', " "))
    }

    pub fn sample_url(&self) -> String {
        self.url("samples/speaker_0.mp3")
    }

    fn url(&self, file: &str) -> String {
        let path = format!("{VOICES_URL}/{}/{file}", self.folder);
        path.bytes().map(|b| if b.is_ascii() { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
    }

    /// Relative to the data folder. Piper on Windows cannot open names with other characters than ASCII.
    pub fn file(&self) -> String {
        format!("voices/{}.onnx", self.key.replace(|c: char| !c.is_ascii(), "_"))
    }
}

/// Something that is downloaded once and kept.
#[derive(Clone, Copy, PartialEq)]
pub enum Model {
    SpeechDetection,
    LanguageDetection,
    /// One of `MODELS`.
    Recognition(&'static str),
    Piper,
    Voice(&'static Voice),
}

impl Model {
    pub fn recognition() -> Vec<Self> {
        let mut models: Vec<_> = MODELS.iter().map(|(file, _)| Self::Recognition(file)).collect();
        models.sort_by_key(|model| model.title());
        [vec![Self::SpeechDetection, Self::LanguageDetection], models].concat()
    }

    pub fn speech() -> Vec<Self> {
        let piper = (!PIPER_IS_BUNDLED).then_some(Self::Piper);
        piper.into_iter().chain(VOICES.iter().map(Self::Voice)).collect()
    }

    pub fn find(id: &str) -> Option<Self> {
        [Self::recognition(), Self::speech()].concat().into_iter().find(|model| model.id() == id)
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::SpeechDetection => "silero_vad.onnx",
            Self::LanguageDetection => "tinylid.bin",
            Self::Recognition(file) => file,
            Self::Piper => "piper",
            Self::Voice(voice) => voice.key,
        }
    }

    pub fn title(self) -> String {
        match self {
            Self::SpeechDetection => "Speech detection".into(),
            Self::LanguageDetection => "Language detection".into(),
            Self::Recognition(file) => {
                let names = LANGUAGES.iter().filter(|(.., model)| *model == file).map(|(name, ..)| *name);
                names.collect::<Vec<_>>().join(", ")
            }
            Self::Piper => "Piper".into(),
            Self::Voice(voice) => voice.title(),
        }
    }

    pub fn details(self) -> String {
        let size = megabytes(self.download_size());
        match self {
            Self::SpeechDetection => format!("Needed for every language, {size}"),
            Self::LanguageDetection => format!("Needed for “Detect language”, {size}"),
            Self::Recognition(_) => size,
            Self::Piper => format!("The speech engine, needed for every voice, {size}"),
            Self::Voice(voice) => {
                let quality = voice.quality.replace("x_low", "very low");
                let speakers =
                    if voice.speakers > 1 { format!(", {} speakers", voice.speakers) } else { String::new() };
                format!("{quality} quality{speakers}, {size}")
            }
        }
    }

    pub fn path(self) -> Result<PathBuf> {
        if self == Self::Piper && PIPER_IS_BUNDLED {
            let path = std::env::current_exe()?.with_file_name("../Resources/piper/piper");
            if path.exists() {
                return Ok(path);
            }
        }
        let file = match self {
            Self::SpeechDetection | Self::LanguageDetection => format!("models/{}", self.id()),
            Self::Recognition(file) => format!("models/{file}.tzf"),
            Self::Piper => format!("piper/piper{}", std::env::consts::EXE_SUFFIX),
            Self::Voice(voice) => voice.file(),
        };
        Ok(data_dir()?.join(file))
    }

    pub fn is_installed(self) -> bool {
        self.path().is_ok_and(|path| path.exists())
    }

    pub fn delete(self) -> Result<()> {
        let path = self.path()?;
        let context = || format!("{} could not be deleted. It may be in use.", self.title());
        if self == Self::Piper {
            return fs::remove_dir_all(path.parent().unwrap()).with_context(context);
        }
        fs::remove_file(&path).with_context(context)?;
        if let Self::Voice(_) = self {
            let _ = fs::remove_file(path.with_extension("onnx.json"));
            let _ = fs::remove_file(path.with_extension("txt"));
        }
        Ok(())
    }

    pub fn installed_size(self) -> u64 {
        match self {
            // A folder, which is about twice as large as its archive.
            Self::Piper => 2 * PIPER.1,
            _ => self.path().and_then(|path| Ok(fs::metadata(path)?.len())).unwrap_or(0),
        }
    }

    fn download_size(self) -> u64 {
        match self {
            Self::SpeechDetection => 1_936_861,
            Self::LanguageDetection => 3_878_012,
            Self::Recognition(file) => MODELS.iter().find(|(model, _)| *model == file).map_or(0, |(_, size)| *size),
            Self::Piper => PIPER.1,
            Self::Voice(voice) => voice.size,
        }
    }

    /// What the model does not work without.
    fn requirement(self) -> Option<Self> {
        match self {
            Self::LanguageDetection | Self::Recognition(_) => Some(Self::SpeechDetection),
            Self::Voice(_) => Some(Self::Piper),
            Self::SpeechDetection | Self::Piper => None,
        }
    }

    fn install(self, progress: &mut dyn FnMut(usize) -> Result<()>) -> Result<()> {
        let path = self.path()?;
        let folder = path.parent().unwrap();
        match self {
            Self::Piper => install_piper(progress),
            Self::Voice(voice) => {
                let file = voice.key;
                fs::create_dir_all(folder)?;
                download(&voice.url("MODEL_CARD"), folder, None, progress)?.persist(path.with_extension("txt"))?;
                download(&voice.url(&format!("{file}.onnx.json")), folder, None, progress)?
                    .persist(path.with_extension("onnx.json"))?;
                let model = download(&voice.url(&format!("{file}.onnx")), folder, Some(voice.sha256), progress)?;
                model.persist(path)?;
                Ok(())
            }
            _ => {
                fs::create_dir_all(folder)?;
                let file = path.file_name().unwrap().to_string_lossy();
                let packed = download(&format!("{TINYASR_URL}/{file}.gz"), folder, None, progress)?;
                let mut unpacked = NamedTempFile::new_in(folder)?;
                std::io::copy(&mut GzDecoder::new(packed.reopen()?), &mut unpacked)
                    .context("The downloaded model is damaged. Try again.")?;
                unpacked.persist(path)?;
                Ok(())
            }
        }
    }
}

/// The given models and everything they need, without what is installed already.
pub fn missing(models: &[Model]) -> Vec<Model> {
    let mut missing = Vec::new();
    for model in models.iter().flat_map(|model| model.requirement().into_iter().chain([*model])) {
        if !model.is_installed() && !missing.contains(&model) {
            missing.push(model);
        }
    }
    missing
}

/// Asked before every download.
pub fn question(models: &[Model]) -> String {
    let list: String =
        models.iter().map(|m| format!("•  {}, {}\n", m.title(), megabytes(m.download_size()))).collect();
    let mut sources = Vec::new();
    for model in models {
        let source = match model {
            Model::Piper => "github.com/rhasspy/piper",
            Model::Voice(_) => "huggingface.co/rhasspy/piper-voices",
            _ => "github.com/dkaraush/tinyasr",
        };
        if !sources.contains(&source) {
            sources.push(source);
        }
    }
    format!(
        "Do you want to download this?\n\n{list}\nIt comes from {} and is kept on this computer. \
         Your files are never uploaded.",
        sources.join(" and ")
    )
}

/// Reports the finished part of all downloads. An error from `progress` stops them.
pub fn install(models: &[Model], progress: impl Fn(f32) -> Result<()>) -> Result<()> {
    let total: u64 = models.iter().map(|model| model.download_size()).sum();
    let mut done = 0;
    progress(0.0)?;
    for model in models {
        model.install(&mut |bytes| {
            done += bytes;
            progress((done as f32 / total as f32).min(1.0))
        })?;
    }
    Ok(())
}

/// The file disappears again unless it is moved to its final place.
fn download(
    url: &str,
    folder: &Path,
    sha256: Option<&str>,
    progress: &mut dyn FnMut(usize) -> Result<()>,
) -> Result<NamedTempFile> {
    const FAILED: &str = "The download failed. Check your internet connection.";
    let mut response = ureq::get(url).call().context(FAILED)?;
    let mut reader = response.body_mut().as_reader();
    let mut file = NamedTempFile::new_in(folder)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let count = reader.read(&mut buffer).context(FAILED)?;
        if count == 0 {
            break;
        }
        file.write_all(&buffer[..count]).context("The download could not be saved.")?;
        hash.update(&buffer[..count]);
        progress(count)?;
    }
    if let Some(expected) = sha256 {
        let actual: String = hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
        ensure!(actual == expected, "The downloaded file is damaged. Try again.");
    }
    Ok(file)
}

fn install_piper(progress: &mut dyn FnMut(usize) -> Result<()>) -> Result<()> {
    ensure!(!PIPER_IS_BUNDLED, "Piper is missing in this build of the program. See BUILDING.md.");
    let data = data_dir()?;
    fs::create_dir_all(&data)?;
    let (archive, _, sha256) = PIPER;
    let file = download(&format!("{PIPER_URL}/{archive}"), &data, Some(sha256), progress)?;

    let unpacked = tempfile::tempdir_in(&data)?;
    #[cfg(windows)]
    zip::ZipArchive::new(file.reopen()?)?.extract(&unpacked)?;
    #[cfg(not(windows))]
    tar::Archive::new(GzDecoder::new(file.reopen()?)).unpack(&unpacked)?;

    // Another download may have been faster.
    if !Model::Piper.is_installed() {
        let _ = fs::remove_dir_all(data.join("piper"));
        fs::rename(unpacked.path().join("piper"), data.join("piper")).context("Piper could not be installed.")?;
    }
    Ok(())
}

fn megabytes(bytes: u64) -> String {
    format!("{} MB", (bytes as f64 / 1e6).round())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_model_can_be_found() {
        let models = [Model::recognition(), Model::speech()].concat();
        assert_eq!(models.len(), 2 + MODELS.len() + usize::from(!PIPER_IS_BUNDLED) + VOICES.len());
        assert!(models.iter().all(|model| Model::find(model.id()) == Some(*model) && model.download_size() > 0));
        assert!(LANGUAGES.iter().all(|(.., file)| MODELS.iter().any(|(model, _)| model == file)));
    }

    #[test]
    fn voice_files_have_plain_names() {
        let voice = VOICES.iter().find(|voice| !voice.key.is_ascii()).unwrap();
        assert!(voice.file().is_ascii() && voice.sample_url().contains("tug%C3%A3o"));
    }
}
