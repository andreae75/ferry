# Ferry

A native GNOME (GTK4 + libadwaita) window for copying and moving files, with
what the default file manager dialog lacks: a visible progress window, speed
and time remaining, pause / resume, and a clear conflict dialog
("Skip / Keep both / Replace", with "Apply to all").

> Licensed under the MIT license.

## Usage

    ferry copy [--to FOLDER] FILE...
    ferry move [--to FOLDER] FILE...

Without `--to` a folder chooser is shown. Each call opens its own window, so
several copies can run at the same time.

### Nautilus integration

    make install install-nautilus

Then right click on files > **Scripts** > *Copy with Ferry* / *Move with Ferry*.
Nautilus does not allow replacing its built-in copy, so Ctrl+C / Ctrl+V keep
working the normal way.

## Build

Ubuntu / Debian:

    sudo apt install rustc cargo libgtk-4-dev libadwaita-1-dev gettext pkg-config
    make install          # installs into ~/.local

## Translations

English (source) and Italian. To add a language copy `po/ferry.pot` to
`po/<lang>.po`, translate it, and run `make install`.

## License

MIT, see `LICENSE`.
