# How search works

Two files: `catalog.bin`, which says what everything is, and `search/`, which says which
entries match words. A hit is a row number in the catalogue and nothing else, so the two
can never disagree about what an entry is called - only about whether it should have been
found, which is a ranking question rather than a consistency one.

## The fields

| field | contents | weight | what it is for |
|---|---|---|---|
| `row` | the catalogue row, as a fast field | - | the answer |
| `name` | the display name, whole words | 12 | `vim`, `calculator` |
| `name_prefix` | leading n-grams, 2 to 12, one set per word | 5 | `calc` while still typing |
| `terms` | package names, commands, keywords, desktop ids, source keys | 3 | `hwloc_calc`, `org.gimp.GIMP` |
| `summary` | the one-line description | 2 | `text editor`, `photo viewer` |
| `tags` | every filter, as `key:value` | - | applications only, one category, one repository |

There is no description field. Alpine publishes none and flatpak's are paragraphs:
matching `the` in twenty thousand of them adds noise to the ranking and a third to the
index's size, and nobody has found an application by typing a word out of its third
sentence.

Both text fields go through one analyser - split on anything that is not a letter or a
digit, case-fold, fold accents - so `prekladac` finds `Překladač`. A distribution that
documents itself in Czech cannot require a person to type háčeks.

A whole phrase in quotes is a phrase query on the name, boosted above everything else:
`"text editor"` puts GNOME Text Editor first rather than letting the two words match
across twenty thousand summaries.

## Prefixes, and what they deliberately miss

`name_prefix` indexes *leading* grams only: `ca`, `cal`, `calc` … `calculator`. That is
what makes typing `calc` find Calculator, and it is why typing `calc` does not find
`libical` - a substring index would, at roughly twice the size and with `al` matching
half the catalogue. The words a person can start typing are the words they see on the
row; the rest is what `terms` and `summary` are for.

One-letter prefixes are not indexed. A single letter matches half the catalogue, and the
whole-word field already answers it.

## Filters are terms

Every filter the interface offers is a term on the `tags` field, not a special case:
`kind:application`, `category:graphics`, `source:apk:main`, `origin:flathub`,
`installed`, `update`. The query builder therefore has one kind of clause, and "installed
applications with an update, from Flathub, in Graphics" is four clauses of the same shape
rather than four code paths. It also means a dump of the index reads as a list of
statements about each entry.

## What decides an entry's kind

Three tiers, in `ufstore-apk`'s classifier, each with a sentence attached that the
application page shows:

- **Application**: it has metainfo saying `type="application"`, or a desktop file with a
  `Name` and no `NoDisplay`, or a component id and a human name.
- **System tool**: a package with no desktop file whose name says what it is and whose
  summary says it is a tool, daemon, module or driver - `apk`, `openrc`, `musl`.
- **Component**: everything else, which is most of a Linux distribution: libraries,
  headers, locales, documentation, fonts, and the `-dev` and `-doc` of both.

Store search and All Apps include applications by default. **Show Packages**
includes the other two kinds, even when the search index is unavailable.
Category pages stay focused on apps. The classification reason appears in
**Technical Details** on the app page.

Search waits 75 ms after the last edit. Pressing Enter submits immediately.
The worker collects the current page and total count in one Tantivy query.
For browsing it caches row positions per catalogue, so scrolling can request
the next 120 entries without decoding every preceding entry.

## Names that do not match

A package is not always named after the application it contains: Alpine's `firefox-esr`
installs `org.mozilla.firefox.desktop`. The mapping is data, not code -
`/usr/share/uflinux/software/aliases.json`, shipped by the data package and compiled with
a small built-in table as the fallback - so a wrong entry is fixed by an update rather
than by a rebuild. An overlay entry wins over the built-in one, and an id that does not
look like a component id is dropped rather than trusted.
