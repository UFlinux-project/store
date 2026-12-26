DOMAIN = uflinux-software
LOCALEDIR ?= /usr/share/locale
POS := $(sort $(wildcard *.po))
.PHONY: pot update check install $(DOMAIN).pot
pot: $(DOMAIN).pot
$(DOMAIN).pot:
	xgettext --from-code=UTF-8 --package-name=$(DOMAIN) --add-comments=Translators: --no-location -L Rust -ktr -kmark -kgroup:1 -ktranslate -ktrn:1,2 -ktrc:1c,2 -kcopies_words:1,2 -o $@ $$(find ../crates/uflinux-software/src ../crates/uflinux-software-refresh/src ../crates/uflinux-software-system/src ../crates/ufstore-core/src ../crates/ufstore-index/src ../crates/ufstore-apk/src ../crates/ufstore-flatpak/src ../crates/ufstore-search/src -name "*.rs" | LC_ALL=C sort)
	xgettext --from-code=UTF-8 --package-name=$(DOMAIN) --add-comments=Translators: --no-location -j -L Desktop -o $@ ../data/org.uflinux.Software.desktop
	xgettext --its=its/metadata.its --from-code=UTF-8 --no-location -j -o $@ ../data/org.uflinux.software.policy
	xgettext --its=its/metadata.its --from-code=UTF-8 --no-location -j -o $@ ../data/org.uflinux.Software.metainfo.xml
	sed -i '/^"POT-Creation-Date:/d' $@
update: pot
	@set -e; for po in $(POS); do msgmerge -U --backup=none "$$po" $(DOMAIN).pot; done
check:
	@set -e; while read -r locale; do \
	  case "$$locale" in \#*|"") continue;; esac; test -f "$$locale.po"; \
	done < GNOME-LINGUAS
	@set -e; for po in $(POS); do msgfmt --check -o /dev/null "$$po"; done
	@msgcmp cs.po $(DOMAIN).pot
install: check
	@set -e; for po in $(POS); do \
	  dir="$(DESTDIR)$(LOCALEDIR)/$${po%.po}/LC_MESSAGES"; \
	  mkdir -p "$$dir"; msgfmt "$$po" -o "$$dir/$(DOMAIN).mo"; \
	done

	@set -e; temp=$$(mktemp -d); trap 'rm -rf "$$temp"' EXIT; \
	for po in $(POS); do cp "$$po" "$$temp"; echo "$${po%.po}" >> "$$temp/LINGUAS"; done; \
	sed '/^[A-Za-z][A-Za-z]*\[/d' ../data/org.uflinux.Software.desktop > "$$temp/org.uflinux.Software.desktop"; \
	mkdir -p "$(DESTDIR)/usr/share/applications"; \
	msgfmt --desktop -d "$$temp" --template="$$temp/org.uflinux.Software.desktop" -o "$(DESTDIR)/usr/share/applications/org.uflinux.Software.desktop"

	@set -e; temp=$$(mktemp -d); trap 'rm -rf "$$temp"' EXIT; \
	for po in $(POS); do cp "$$po" "$$temp"; echo "$${po%.po}" >> "$$temp/LINGUAS"; done; \
	sed '/^[[:space:]]*<[^>]* xml:lang=/d' ../data/org.uflinux.software.policy > "$$temp/org.uflinux.software.policy"; \
	mkdir -p "$(DESTDIR)/usr/share/polkit-1/actions"; \
	GETTEXTDATADIRS="$(CURDIR)" msgfmt --xml -d "$$temp" --template="$$temp/org.uflinux.software.policy" -o "$(DESTDIR)/usr/share/polkit-1/actions/org.uflinux.software.policy"

	@set -e; temp=$$(mktemp -d); trap 'rm -rf "$$temp"' EXIT; \
	for po in $(POS); do cp "$$po" "$$temp"; echo "$${po%.po}" >> "$$temp/LINGUAS"; done; \
	sed '/^[[:space:]]*<[^>]* xml:lang=/d' ../data/org.uflinux.Software.metainfo.xml > "$$temp/org.uflinux.Software.metainfo.xml"; \
	mkdir -p "$(DESTDIR)/usr/share/metainfo"; \
	GETTEXTDATADIRS="$(CURDIR)" msgfmt --xml -d "$$temp" --template="$$temp/org.uflinux.Software.metainfo.xml" -o "$(DESTDIR)/usr/share/metainfo/org.uflinux.Software.metainfo.xml"
