use tinyasr::Word;

use crate::Subtitle;

const MAX_SECONDS: f32 = 6.0;
const MIN_MILLISECONDS: i32 = 1000;
/// A pause this long starts a new subtitle, in seconds.
const PAUSE: f32 = 0.8;

/// Groups recognized words into subtitles of at most two lines.
pub fn group_words(words: &[Word], line_width: usize) -> Vec<Subtitle> {
    let mut subtitles = Vec::new();
    for sentence in words.chunk_by(|a, b| !ends_sentence(&a.text) && b.start - a.end < PAUSE) {
        split_sentence(sentence, 2 * line_width, &mut subtitles);
    }

    // Keep short subtitles on screen long enough to read, without running into the next one.
    for i in 0..subtitles.len() {
        let next_start = subtitles.get(i + 1).map_or(i32::MAX, |next| next.start);
        let subtitle = &mut subtitles[i];
        subtitle.end = subtitle.end.max(subtitle.start + MIN_MILLISECONDS).min(next_start);
    }
    subtitles
}

/// Halves a sentence until every part fits, preferably after a comma.
fn split_sentence(words: &[Word], max_width: usize, subtitles: &mut Vec<Subtitle>) {
    let (first, last) = (&words[0], &words[words.len() - 1]);
    let text = join(words);
    if words.len() == 1 || (width(&text) <= max_width && last.end - first.start <= MAX_SECONDS) {
        subtitles.push(Subtitle {
            start: milliseconds(first.start),
            end: milliseconds(last.end),
            text: text.into(),
        });
        return;
    }

    let total = width(&text);
    let cost = |at: &usize| {
        let left = width(&join(&words[..*at]));
        let bonus = if words[at - 1].text.ends_with([',', ';', ':', '，', '、']) { total / 3 } else { 0 };
        (2 * left).abs_diff(total) as i64 - bonus as i64
    };
    let middle = (1..words.len()).min_by_key(cost).unwrap();
    split_sentence(&words[..middle], max_width, subtitles);
    split_sentence(&words[middle..], max_width, subtitles);
}

fn join(words: &[Word]) -> String {
    let mut text = String::new();
    for word in words {
        if !text.is_empty() && !word.join {
            text.push(' ');
        }
        text.push_str(&word.text);
    }
    text
}

fn ends_sentence(word: &str) -> bool {
    word.trim_end_matches(['"', '\'', ')', '”', '’', '»']).ends_with(['.', '?', '!', '…', '。', '？', '！', '।', '۔', '؟'])
}

/// Characters, with the wide ones of Chinese, Japanese and Korean counted twice.
fn width(text: &str) -> usize {
    text.chars().map(|c| if c >= '\u{2e80}' { 2 } else { 1 }).sum()
}

fn milliseconds(seconds: f32) -> i32 {
    (seconds * 1000.0).round() as i32
}

pub fn to_srt(subtitles: impl Iterator<Item = Subtitle>, line_width: usize) -> String {
    subtitles
        .enumerate()
        .map(|(i, subtitle)| {
            let start = format_time(subtitle.start).replace('.', ",");
            let end = format_time(subtitle.end).replace('.', ",");
            format!("{}\n{start} --> {end}\n{}\n\n", i + 1, wrap(&subtitle.text, line_width))
        })
        .collect()
}

/// Only the text, one subtitle per line.
pub fn to_txt(subtitles: impl Iterator<Item = Subtitle>) -> String {
    subtitles.map(|subtitle| format!("{}\n", subtitle.text)).collect()
}

pub fn to_vtt(subtitles: impl Iterator<Item = Subtitle>, line_width: usize) -> String {
    let cues: String = subtitles
        .map(|subtitle| {
            let (start, end) = (format_time(subtitle.start), format_time(subtitle.end));
            let text = subtitle.text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
            format!("{start} --> {end}\n{}\n\n", wrap(&text, line_width))
        })
        .collect();
    format!("WEBVTT\n\n{cues}")
}

/// Breaks long text into two lines of similar length.
fn wrap(text: &str, line_width: usize) -> String {
    let total = width(text);
    let middle = text.match_indices(' ').map(|(i, _)| i).min_by_key(|&i| (2 * width(&text[..i])).abs_diff(total));
    match middle {
        Some(i) if total > line_width => format!("{}\n{}", &text[..i], &text[i + 1..]),
        _ => text.to_string(),
    }
}

pub fn format_time(milliseconds: i32) -> String {
    let seconds = milliseconds / 1000;
    format!("{:02}:{:02}:{:02}.{:03}", seconds / 3600, seconds / 60 % 60, seconds % 60, milliseconds % 1000)
}

/// Reads "01:02:03.456", also with a comma or without the leading parts.
pub fn parse_time(text: &str) -> Option<i32> {
    let mut seconds = 0.0;
    for part in text.trim().replace(',', ".").split(':') {
        let value: f64 = part.parse().ok()?;
        if !value.is_finite() || value < 0.0 {
            return None;
        }
        seconds = seconds * 60.0 + value;
    }
    Some((seconds * 1000.0).round() as i32)
}

/// Reads SRT and VTT. Blocks without a valid time line, such as comments, are left out.
pub fn parse(content: &str) -> Vec<Subtitle> {
    let content = content.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let mut subtitles: Vec<_> = content.split("\n\n").filter_map(parse_block).collect();
    subtitles.sort_by_key(|subtitle| subtitle.start);
    subtitles
}

fn parse_block(block: &str) -> Option<Subtitle> {
    let mut lines = block.lines().skip_while(|line| !line.contains("-->"));
    let (start, end) = lines.next()?.split_once("-->")?;
    // VTT allows settings such as "align:start" after the end time.
    let end = end.split_whitespace().next()?;
    let text = lines.map(str::trim).collect::<Vec<_>>().join(" ");
    let text = text.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&");
    let (start, end) = (parse_time(start)?, parse_time(end)?);
    (start < end && !text.is_empty()).then(|| Subtitle { start, end, text: text.into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One word every half second.
    fn words(text: &str) -> Vec<Word> {
        let word = |(i, text): (usize, &str)| {
            let start = i as f32 * 0.5;
            Word { text: text.into(), start, end: start + 0.4, join: false }
        };
        text.split(' ').enumerate().map(word).collect()
    }

    fn subtitle(start: i32, end: i32, text: &str) -> Subtitle {
        Subtitle { start, end, text: text.into() }
    }

    #[test]
    fn sentences_become_separate_subtitles() {
        let subtitles = group_words(&words("Hello there, friend. How are you?"), 42);
        assert_eq!(subtitles, [subtitle(0, 1400, "Hello there, friend."), subtitle(1500, 2900, "How are you?")]);
    }

    #[test]
    fn a_pause_starts_a_new_subtitle() {
        let mut words = words("one two three four");
        for word in &mut words[2..] {
            word.start += 2.0;
            word.end += 2.0;
        }
        let texts: Vec<_> = group_words(&words, 42).into_iter().map(|s| s.text).collect();
        assert_eq!(texts, ["one two", "three four"]);
    }

    #[test]
    fn long_sentences_are_split_without_losing_words() {
        let text = "this sentence keeps going for quite a while, because nobody ever told the speaker \
                    that taking a short break now and then would make reading along so much easier";
        let subtitles = group_words(&words(text), 42);
        assert!(subtitles.iter().all(|s| width(&s.text) <= 84 && s.end - s.start <= 6000));
        assert!(subtitles.windows(2).all(|pair| pair[0].end <= pair[1].start));
        let joined: Vec<_> = subtitles.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(joined.join(" "), text);
    }

    #[test]
    fn short_subtitles_stay_on_screen_until_the_next_one() {
        let subtitles = group_words(&words("Yes. No."), 42);
        assert_eq!(subtitles, [subtitle(0, 500, "Yes."), subtitle(500, 1500, "No.")]);
    }

    #[test]
    fn exports_srt() {
        let long = "This line is long enough that it has to be broken in two.";
        let subtitles = [subtitle(0, 1500, "Hi."), subtitle(3_723_004, 3_725_000, long)];
        let expected = "1\n00:00:00,000 --> 00:00:01,500\nHi.\n\n\
                        2\n01:02:03,004 --> 01:02:05,000\nThis line is long enough that\nit has to be broken in two.\n\n";
        assert_eq!(to_srt(subtitles.into_iter(), 42), expected);
    }

    #[test]
    fn exports_vtt() {
        let vtt = to_vtt([subtitle(0, 1500, "Q&A <live>")].into_iter(), 42);
        assert_eq!(vtt, "WEBVTT\n\n00:00:00.000 --> 00:00:01.500\nQ&amp;A &lt;live&gt;\n\n");
    }

    #[test]
    fn reads_its_own_exports() {
        let long = "A line long enough to be broken in two when exported.";
        let subtitles = [subtitle(0, 1500, "Q&A <live>"), subtitle(61_000, 65_000, long)];
        assert_eq!(parse(&to_srt(subtitles.clone().into_iter(), 42)), subtitles);
        assert_eq!(parse(&to_vtt(subtitles.clone().into_iter(), 42)), subtitles);
    }

    #[test]
    fn reads_files_of_other_programs() {
        let vtt = "\u{feff}WEBVTT\r\n\r\nNOTE a comment\r\n\r\n\
                   intro\r\n00:01.000 --> 00:02.500 align:start\r\nHello\r\nthere\r\n";
        assert_eq!(parse(vtt), [subtitle(1000, 2500, "Hello there")]);
        assert_eq!(parse("just some text"), []);
    }

    #[test]
    fn parses_times() {
        assert_eq!(parse_time("01:02:03.004"), Some(3_723_004));
        assert_eq!(parse_time(" 02:03,5 "), Some(123_500));
        assert_eq!(parse_time("7"), Some(7000));
        for invalid in ["", "abc", "1:-2", "1::2", "nan"] {
            assert_eq!(parse_time(invalid), None);
        }
    }
}
