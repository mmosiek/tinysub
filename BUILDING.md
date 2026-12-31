# Building TinySub

You need [Rust](https://rustup.rs) and the libraries below.

## Windows

1. Install the C++ build tools of Visual Studio.
2. Install FFmpeg: `winget install BtbN.FFmpeg.GPL.9.0`
3. Download `mpv-dev-x86_64-*.7z` from [mpv-winbuild-cmake](https://github.com/shinchiro/mpv-winbuild-cmake/releases)
   and copy two files into a folder named `mpv-dev` here: `libmpv-2.dll`, and `libmpv.dll.a` renamed to `mpv.lib`.
4. Run `cargo run --release`.

If linking fails with `LNK1104`, the path of this folder is too long. Move the folder, or set `CARGO_TARGET_DIR` to a
short path.

## Linux

TinySub needs mpv 0.35 or newer. On Ubuntu 24.04, Debian 13 and newer:

```sh
sudo apt install build-essential pkg-config libfontconfig-dev libmpv-dev ffmpeg xdg-desktop-portal
cargo run --release
```

On Fedora the packages are `gcc pkgconf fontconfig-devel mpv-devel ffmpeg`, on Arch `base-devel fontconfig mpv ffmpeg`.

## Tests

`cargo test` runs the quick tests. One more test speaks a text, recognizes it again and compares the two. It downloads
about 125 MB into the folder you choose:

```sh
TINYSUB_DATA=/tmp/tinysub cargo test --release -- --ignored
```

`TINYSUB_DATA` also keeps the program itself away from your real settings, models and backups. Without it they are in
`%LOCALAPPDATA%\tinysub` on Windows and `~/.local/share/tinysub` on Linux.

## Releases

Pushing a tag such as `v0.1.0` builds TinySub on GitHub for Windows and Linux and publishes both as a release. The
version in `Cargo.toml` has to match the tag.

## Notes

- `vendor/tinyasr` holds the unmodified sources of tinyasr at commit `c2e03f2`. Its repository carries over 1 GB of
  models, which Cargo would download otherwise. After an update, change the commit in `TINYASR_URL` in `src/models.rs`.
- `src/voices.tsv` lists the voices as of April 2026. Later ones only work with the Python version of Piper.
