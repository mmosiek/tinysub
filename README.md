# TinySub

Turn the speech in your videos and recordings into subtitles. TinySub runs entirely on your own computer: no account,
no cloud, no uploads.

![TinySub showing a video and its subtitles](docs/screenshot.png)

## Features

- Subtitles from video and audio files: MP4, MKV, MP3, WAV and more
- Many languages, detected automatically
- Built-in player and subtitle editor
- Export to SRT, VTT or plain text
- Text to speech: listen to a text, or have your subtitles read aloud and saved as MP3 or WAV
- Automatic backups of your work

## Download

Get the latest version from the [Releases page](https://github.com/mmosiek/tinysub/releases/latest).

**Windows 10 and 11:** download `tinysub-windows-x64-setup.exe` and run it. If you would rather not install anything,
take the `.zip`, unpack it and run `tinysub.exe`. Windows may warn you about an unknown publisher, because the program
is not signed: click **More info**, then **Run anyway**.

**macOS 15 and newer, Apple Silicon only:** download the `.dmg`, open it and drag TinySub to Applications. The program
is not notarized by Apple, so macOS blocks it the first time. Open **System Settings → Privacy & Security**, scroll down
and click **Open Anyway**.

**Linux:** download the `.AppImage`, make it executable and run it. It needs a distribution from 2024 or newer, such
as Ubuntu 24.04, Debian 13 or Fedora 40.

```sh
chmod +x tinysub-linux-x86_64.AppImage
./tinysub-linux-x86_64.AppImage
```

You can also [build it yourself](BUILDING.md).

## How to use it

1. Click **Open File** or drop a file on the window.
2. Click **Generate Subtitles**.
3. Correct what needs correcting, then export.

The first time, TinySub asks before it downloads the speech model for your language (30–40 MB). After that it works
offline. You can manage languages and voices in **Settings → Models**.

## Good to know

- Everything is generated on the processor. A graphics card is only used to play the video.
- Voices have different licenses. Check the license of a voice before you publish a recording made with it.

## License

TinySub is free software under the [GNU General Public License v3](LICENSE).

It is built with [tinyasr](https://github.com/dkaraush/tinyasr), [Piper](https://github.com/rhasspy/piper),
[Slint](https://slint.dev), [mpv](https://mpv.io) and [FFmpeg](https://ffmpeg.org).
