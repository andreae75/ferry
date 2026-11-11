PREFIX ?= $(HOME)/.local
LANGS  := $(basename $(notdir $(wildcard po/*.po)))

all:
	cargo build --release

install: all
	install -Dm755 target/release/ferry $(PREFIX)/bin/ferry
	for l in $(LANGS); do \
	  install -d $(PREFIX)/share/locale/$$l/LC_MESSAGES; \
	  msgfmt -o $(PREFIX)/share/locale/$$l/LC_MESSAGES/ferry.mo po/$$l.po; \
	done

# Adds "Copy with Ferry" / "Move with Ferry" to Nautilus > Scripts
install-nautilus:
	install -Dm755 nautilus/copy.sh "$(HOME)/.local/share/nautilus/scripts/Copy with Ferry"
	install -Dm755 nautilus/move.sh "$(HOME)/.local/share/nautilus/scripts/Move with Ferry"

# Regenerates the translation template and merges it into each language
pot:
	xgettext --from-code=UTF-8 -L C -k -ktr -ktrf -ktrn:1,2 --package-name=ferry -o po/ferry.pot src/*.rs
	for l in $(LANGS); do msgmerge -U po/$$l.po po/ferry.pot; done

uninstall:
	rm -f $(PREFIX)/bin/ferry
	for l in $(LANGS); do rm -f $(PREFIX)/share/locale/$$l/LC_MESSAGES/ferry.mo; done

.PHONY: all install install-nautilus pot uninstall
