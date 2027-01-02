//! A local, read-only lookup. No refresh, user file names, or package operations.
use std::process::ExitCode;
use ufstore_catalog::{Aliases, CatalogView, EntryKind, backing::Backing};
use ufstore_core::{ComponentId, SourceKind, paths};

fn lookup(view: &CatalogView<'_>, aliases: &Aliases, ids: &[String]) -> Vec<serde_json::Value> {
    let mut seen = std::collections::BTreeSet::new();
    ids.iter()
        .filter_map(|raw| {
            let id = ComponentId::new(raw)?;
            let entry = view.find(&id).or_else(|| {
                let alias = aliases.component_for(raw)?;
                view.find(&ComponentId::new(alias)?)
            })?;
            let canonical = entry.id.as_str();
            if entry.kind != EntryKind::Application
                || entry.offerings.is_empty()
                || !seen.insert(canonical.to_owned())
            {
                return None;
            }
            // The native Steam recommendation is specifically the desktop Flatpak.
            if canonical == "com.valvesoftware.steam"
                && !entry
                    .offerings
                    .iter()
                    .any(|o| o.kind == SourceKind::Flatpak)
            {
                return None;
            }
            Some(serde_json::json!({
                "id": canonical,
                "name": entry.name,
                "installed": entry.is_installed(),
                "launcher": entry.launcher()
            }))
        })
        .collect()
}

fn valid(ids: &[String]) -> bool {
    (1..=16).contains(&ids.len())
        && ids.iter().all(|s| {
            !s.starts_with(['-', '.'])
                && !s.is_empty()
                && s.len() <= 255
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-+".contains(&c))
        })
}
pub(super) fn run(ids: Vec<String>) -> ExitCode {
    if !valid(&ids) {
        return ExitCode::FAILURE;
    }
    let rows = Backing::read(&paths::catalog_path())
        .ok()
        .and_then(|b| {
            let view = CatalogView::open(b.bytes()).ok()?;
            let aliases = super::published_aliases().unwrap_or_else(Aliases::builtin);
            Some(lookup(&view, &aliases, &ids))
        })
        .unwrap_or_default();
    println!("{}", serde_json::Value::Array(rows));
    ExitCode::SUCCESS
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_lookup_identifiers() {
        for value in [
            "",
            "--install",
            "/tmp/setup.exe",
            "https://example.com",
            "%u",
        ] {
            assert!(!valid(&[value.to_string()]));
        }
        assert!(valid(&[
            "org.mozilla.firefox".to_string(),
            "vlc".to_string()
        ]));
        assert!(!valid(&vec![String::from("a"); 17]));
    }
    #[test]
    fn unknown_apps_are_not_offered() {
        let bytes = ufstore_catalog::CatalogWriter::new(&[]).build(10);
        let view = CatalogView::open(&bytes).unwrap();
        assert_eq!(
            lookup(&view, &Aliases::builtin(), &["firefox".into()]),
            Vec::<serde_json::Value>::new()
        );
    }
}
