# <img src="data/org.ferry.Ferry.svg" width="40" alt=""> Ferry

A native GNOME window (Rust, GTK4, libadwaita) to copy and move files, with
what the default file manager dialog lacks: a visible progress window with a
speed graph, pause and resume, a real queue you can reorder, and careful
handling of your data.

Part of **Rustbox**, a collection of small Rust programs, together with [Rustabile](https://github.com/andreae75/rustabile) (a music player).

<p align="center">
  <img src="docs/screenshots/main.png" width="520"
       alt="Ferry copying a folder: progress bar, speed graph, remaining time and the pause, skip, stop and queue buttons">
</p>

## Features

- Progress, speed graph (collapsible), pause and resume.
- Estimated remaining time based on the average speed of the whole operation,
  so it does not jump around. It appears after a few seconds of copying.
- **One window, one queue.** Every `ferry copy` or `ferry move`, from the
  command line, Nautilus or drag and drop, is queued and runs in order.
- **Drag and drop** more files onto the window: Ferry asks where they go.
- Two stop buttons: **skip** the current operation, or **stop all**.
- Warns before queueing something that overlaps a folder already in use.
- Asks about existing items as soon as they are queued, so the queue can then
  run unattended.
- English, Italian, French, German, Spanish and Portuguese.

## The queue

The round list button opens the queue. The current operation is position 0.
Click a row to select it; the highlight follows the operation when you move it.
Right-click a waiting operation to move it up or down, or to remove it;
right-click the current one to pause it, skip it or stop everything. An icon
tells copies from moves.

<p align="center">
  <img src="docs/screenshots/queue.png" width="820"
       alt="The queue window: position, operation, source, destination and status of three operations">
</p>

## Existing files and folders

If the destination already has a folder with the same name, Ferry asks whether
to **Merge** it (as Files does), keep both, skip it or cancel. Merging never
deletes the existing folder and still asks about each file that would be
replaced. "Apply to all" covers the whole selection.

<p align="center">
  <img src="docs/screenshots/merge.png" width="300"
       alt="Dialog asking to merge, keep both, skip or cancel because the folder already exists">
</p>

## Data safety

- **Move** deletes a source only after its copy has been flushed to disk and
  its size checked. Within one filesystem a move is a simple rename.
- **Replace** writes a temporary `.ferry-part-*` file next to the old one and
  renames it over only when complete: cancelling or failing keeps the old
  file. This needs free space for both.
- A cancelled copy leaves no partial file. Files already completed stay at the
  destination.

Current limits:

- Content is not compared after copying (verification is planned).
- Free space is not checked in advance.
- Folder timestamps and permissions, extended attributes and hard links are
  not preserved.
- The queue is not saved: closing the window drops it (Ferry asks first).

## Usage

    ferry copy [--to FOLDER] FILE...
    ferry move [--to FOLDER] FILE...

Without `--to` a folder chooser is shown.

## Install

Requirements: GTK 4.10 or later, libadwaita 1.6 or later, and Rust 1.92 or
later (use [rustup](https://rustup.rs) if your distribution ships an older
one).

On Ubuntu / Debian:

    sudo apt install libgtk-4-dev libadwaita-1-dev gettext pkg-config build-essential
    git clone https://github.com/andreae75/ferry
    cd ferry
    make install            # installs into ~/.local

To build a `.deb` package (it ends up in `dist/`; build it on the Debian or Ubuntu release you target):

    ./pacchetto.sh

### Windows (WinUI 3, experimental)

A native front end built with
[windows-reactor](https://github.com/microsoft/windows-rs/tree/master/crates/libs/reactor),
which is itself a preview. It shares the copy engine with the GNOME version. It
builds and runs on Windows but has had **only brief testing**: try it on files
you can afford to lose.

Requirements: Rust 1.95 or later with the MSVC toolchain, and the Visual Studio
Build Tools with "Desktop development with C++".

    git clone https://github.com/andreae75/ferry
    cd ferry
    cargo build -p ferry-winui --release
    target\release\ferry-winui.exe copy C:\path\to\files

The result is a single `.exe`. It needs the Windows App Runtime 2 on the
machine, and offers to install it when it is missing. Not there yet: a single shared window across launches, Explorer menu
entries, an installer, and a confirmation when closing with queued operations.
Symbolic links need Developer Mode, and NTFS alternate data streams are not
copied.

### macOS (AppKit, experimental)

A native Mac window (AppKit, through the `objc2` crates) on the same copy
engine, with the common Mac parts from
[rustbox](https://github.com/andreae75/rustbox). Like the Windows one it has had
**only brief testing**.

Requirements: Rust and the Xcode Command Line Tools, plus `jq` to build the app.

    git clone https://github.com/andreae75/ferry
    cd ferry
    git switch macos
    macos/crea-app.sh       # builds Ferry.app into ~/Applications/Rustbox

Drop files and folders on the window or on the Dock icon, or use File ▸ Copy… /
Move…: Ferry asks where they go. Questions (existing items, overlaps) are native
alerts. From a terminal:

    ~/Applications/Rustbox/Ferry.app/Contents/MacOS/Ferry copy --to ~/Backup ~/Documents/file.txt

The language follows the Mac; `FERRY_LANG=it` forces one. Not there yet: Finder
menu entries and Finder-style tags and extended attributes are not copied.

### Nautilus integration

    make install-nautilus

Then right-click files > **Scripts** > *Copy with Ferry* / *Move with Ferry*.
Nautilus does not allow replacing its built-in copy, so Ctrl+C / Ctrl+V keep
working the normal way.

`make uninstall` removes the program.

## Translations

The source strings are English; Italian, French, German, Spanish and
Portuguese are included. French, German, Spanish and Portuguese have not been
reviewed by native speakers yet: corrections are welcome. To add a language
copy `po/ferry.pot` to `po/<lang>.po`, translate it and run `make install`.

## Development

    cargo test

The code is split in `core/` (engine, queue, translations; no user interface),
`src/` (GTK) and `winui/` (Windows).

Ferry was written with the help of [Claude Code](https://claude.com/claude-code).
It is young software: keep a backup of anything you cannot lose.

## License

[MIT](LICENSE)
