# Ferry

A native GNOME (GTK4 + libadwaita) window for copying and moving files, with
what the default file manager dialog lacks: a visible progress window, speed
and time remaining, pause / resume, and a clear conflict dialog
("Skip / Keep both / Replace", with "Apply to all").

> Licensed under the MIT license.

## Usage

    ferry copy [--to FOLDER] FILE...
    ferry move [--to FOLDER] FILE...

Without `--to` a folder chooser is shown. There is one Ferry window. Every item, from the command line, Nautilus or
drag and drop, is an operation of its own in its queue ("Apply to all" still
covers the whole selection). Each is added to the queue: operations run one at a time, in order.
The main window shows how many operations are in the queue; the round list
button (**Show queue**) opens a grid. The current operation is position 0;
right-click a waiting one to move it up or down or remove it, and the
current one to pause it, skip it or stop everything. Under the progress bar
there are two stop buttons: **skip** (only this one, the next starts) and
**stop all** (this one and the whole queue). An icon
tells copies from moves. If a new operation touches a
folder, or a subfolder, already used by a running or waiting one, Ferry
explains the overlap and asks before queueing it.

Drag more files onto the window to copy or move them too (same operation as
the current one): Ferry asks for the destination and queues them as a new
operation.

### Nautilus integration

    make install install-nautilus

Then right click on files > **Scripts** > *Copy with Ferry* / *Move with Ferry*.
Nautilus does not allow replacing its built-in copy, so Ctrl+C / Ctrl+V keep
working the normal way.

## Data safety

- **Move** deletes a source only after the copy has been flushed to disk and
  its size checked.
- **Replace** writes a temporary `.ferry-part-*` file next to the old one and
  renames it over only when complete. This needs free space for both.

If the destination already has a folder with the same name, Ferry asks,
as soon as the operation is queued, whether to **Merge** (as Files does), keep both, or skip it. Merging never
deletes the existing folder.

## Build

Ubuntu / Debian:

    sudo apt install rustc cargo libgtk-4-dev libadwaita-1-dev gettext pkg-config
    make install          # installs into ~/.local

## Translations

English (source) and Italian. To add a language copy `po/ferry.pot` to
`po/<lang>.po`, translate it, and run `make install`.

## License

MIT, see `LICENSE`.
