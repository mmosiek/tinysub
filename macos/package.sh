#!/bin/bash
# Puts the program and everything it needs into TinySub.app and a disk image. Run build-piper.sh first.
set -euo pipefail

version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
folder="$(mktemp -d)"
contents="$folder/TinySub.app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources" "$contents/Frameworks"

sed "s/VERSION/$version/" macos/Info.plist > "$contents/Info.plist"
cp target/release/tinysub "$(brew --prefix)/bin/ffmpeg" "$contents/MacOS"
chmod u+w "$contents/MacOS/"*
cp -R piper LICENSE "$contents/Resources"

icon="$folder/tinysub.iconset"
mkdir "$icon"
for size in 16 32 128 256 512; do
  rsvg-convert -w $size -h $size assets/tinysub.svg -o "$icon/icon_${size}x$size.png"
  rsvg-convert -w $((2 * size)) -h $((2 * size)) assets/tinysub.svg -o "$icon/icon_${size}x$size@2x.png"
done
iconutil -c icns "$icon" -o "$contents/Resources/tinysub.icns"
rm -r "$icon"

dylibbundler --bundle-deps --overwrite-files --search-path "$(brew --prefix)/lib" \
  --fix-file "$contents/MacOS/tinysub" --fix-file "$contents/MacOS/ffmpeg" \
  --dest-dir "$contents/Frameworks" --install-path @executable_path/../Frameworks/ < /dev/null

for file in "$contents/MacOS/"* "$contents/Frameworks/"*; do
  # dylibbundler adds the same search path several times, and macOS refuses such files.
  for path in $(otool -l "$file" | awk '/LC_RPATH/ { found = 1 } found && $1 == "path" { print $2; found = 0 }' | sort | uniq -d); do
    while [ "$(otool -l "$file" | grep -cF "path $path (")" -gt 1 ]; do
      install_name_tool -delete_rpath "$path" "$file"
    done
  done
  if otool -L "$file" | tail -n +2 | grep "$(brew --prefix)"; then
    echo "$file still needs Homebrew" >&2
    exit 1
  fi
done

codesign --force --sign - "$contents/Frameworks/"* "$contents/Resources/piper/"*.dylib "$contents/Resources/piper/piper"
codesign --force --sign - "$contents/MacOS/ffmpeg"
codesign --force --sign - "$folder/TinySub.app"
codesign --verify --deep --strict "$folder/TinySub.app"

ln -s /Applications "$folder/Applications"
hdiutil create -volname TinySub -srcfolder "$folder" -format UDZO -ov tinysub-macos-arm64.dmg
