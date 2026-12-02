//! Metadata from the public hub feeds used by the UFLinux web store.

use std::{collections::BTreeMap, path::Path, time::Duration};

use ufstore_apk::ComponentMeta;
use ufstore_core::{ComponentId, atomic};
use ufstore_http::{Fetch, FetchRequest, FetchState, sha256_hex};

use crate::offers::AvailableRef;

pub fn cache_key(value: &str) -> String {
    sha256_hex(value.as_bytes())
}

pub fn flathub(root: &Path, arch: &str, offline: bool) -> (Vec<ComponentMeta>, Option<String>) {
    let path = root.join(format!("flathub-{arch}.xml.gz"));
    let url = format!("https://dl.flathub.org/repo/appstream/{arch}/appstream.xml.gz");
    let validators = root.join("flathub-http.json");
    let mut downloads = FetchState::load_from(&validators);
    let mut issue = None;
    if !offline {
        match Fetch::new().get(
            &url,
            downloads.get(&url).filter(|_| path.is_file()),
            24 * 1024 * 1024,
        ) {
            Ok(reply) if reply.not_modified => {}
            Ok(reply) => match crate::appstream::decode_catalogue(&reply.bytes, "flathub") {
                Ok(rows) if !rows.is_empty() => {
                    if atomic::write(&path, &reply.bytes, 0o600).is_ok() {
                        downloads.insert(
                            &url,
                            FetchState::record_for(
                                reply.etag.as_deref(),
                                reply.last_modified.as_deref(),
                                reply.bytes.len() as u64,
                                None,
                            ),
                        );
                        let _ = downloads.save_to(&validators);
                    }
                    return (flathub_media(rows), None);
                }
                _ => issue = Some("Flathub returned an unreadable AppStream catalogue".into()),
            },
            Err(error) => issue = Some(error.to_string()),
        }
    }
    let cached = crate::appstream::read_catalogue(&path, "flathub").unwrap_or_default();
    (flathub_media(cached), issue)
}

fn flathub_media(mut rows: Vec<ComponentMeta>) -> Vec<ComponentMeta> {
    let upstream = |value: &String| value.starts_with("https://dl.flathub.org/");
    for row in &mut rows {
        row.icons.retain(upstream);
        row.screenshots.retain(upstream);
    }
    rows
}

pub fn flatpark(
    root: &Path,
    refs: &[AvailableRef],
    offline: bool,
) -> (Vec<ComponentMeta>, Option<String>) {
    let mut rows = Vec::new();
    let mut pages = BTreeMap::new();
    let mut queued = BTreeMap::new();
    for reference in refs {
        let id = &reference.name;
        if reference.branch != "stable"
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
            || queued.contains_key(id)
        {
            continue;
        }
        let path = root.join("flatpark").join(format!("{id}.json"));
        let fresh = path
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(86_400));
        let cached: Option<ComponentMeta> = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        if (offline || fresh) && cached.is_some() {
            rows.extend(cached);
        } else if !offline {
            pages.insert(id.clone(), format!("{FLATPARK_ORIGIN}/apps/{id}"));
            queued.insert(id.clone(), (path, cached));
        }
    }
    let mut failures = 0;
    let client = Fetch::new();
    let pages: Vec<_> = pages.iter().collect();
    for batch in pages.chunks(32) {
        let failures_before = failures;
        let requests: Vec<_> = batch
            .iter()
            .map(|(_, url)| FetchRequest {
                url,
                previous: None,
                max_bytes: 1024 * 1024,
                whole: Some(Duration::from_secs(10)),
            })
            .collect();
        for ((id, _), reply) in batch.iter().zip(client.get_all(&requests, 8)) {
            let Some((path, cached)) = queued.remove(*id) else {
                continue;
            };
            let row = reply
                .ok()
                .filter(|reply| reply.url.starts_with("https://flatpark.org/"))
                .and_then(|reply| flatpark_document(id, &String::from_utf8_lossy(&reply.bytes)));
            if let Some(row) = row {
                let _ = atomic::write_json(&path, &row);
                rows.push(row);
            } else {
                failures += 1;
                rows.extend(cached);
            }
        }
        if failures - failures_before == batch.len() {
            break;
        }
    }
    failures += queued.len();
    rows.extend(queued.into_values().filter_map(|(_, cached)| cached));
    let issue =
        (failures != 0).then(|| format!("{failures} FlatPark listings could not be refreshed"));
    (rows, issue)
}

pub fn merge_metadata(
    primary: Vec<ComponentMeta>,
    fallback: Vec<ComponentMeta>,
) -> Vec<ComponentMeta> {
    let mut rows = BTreeMap::<_, ComponentMeta>::new();
    for row in primary.into_iter().chain(fallback) {
        let Some(id) = ComponentId::new(&row.id) else {
            continue;
        };
        rows.entry(id).and_modify(|first| {
            fn empty<T: Default>(_: &T) -> T { T::default() }
            macro_rules! fill {
                ($($field:ident),+) => {
                    $(if first.$field == empty(&first.$field) { first.$field = row.$field.clone(); })+
                };
            }
            fill!(name, summary, description, categories, keywords, icons, screenshots, project_license, urls);
        }).or_insert(row);
    }
    rows.into_values().collect()
}

const FLATPARK_ORIGIN: &str = "https://flatpark.org";

fn flatpark_document(id: &str, text: &str) -> Option<ComponentMeta> {
    use scraper::{Element, Html, Selector};

    let document = Html::parse_document(text);
    let select = |query| Selector::parse(query).expect("static FlatPark selector");
    let listing = document
        .select(&select("script[type='application/ld+json']"))
        .filter_map(|script| {
            serde_json::from_str::<serde_json::Value>(&script.text().collect::<String>()).ok()
        })
        .find(|listing| listing["@type"].as_str() == Some("SoftwareApplication"))
        .unwrap_or_default();
    let field = |pointer| {
        listing
            .pointer(pointer)?
            .as_str()
            .filter(|value| !value.trim().is_empty())
    };
    let meta = |query| document.select(&select(query)).next()?.attr("content");
    let name = field("/name")
        .map(str::to_owned)
        .or_else(|| meta("meta[property='og:title']").and_then(application_name))
        .or_else(|| {
            id.rsplit('.')
                .next()
                .filter(|part| !part.is_empty())
                .map(str::to_owned)
        })?;
    let summary = field("/description").map(str::to_owned).unwrap_or_else(|| {
        marketing_stripped(meta("meta[name='description']").unwrap_or_default())
    });
    let description = document
        .select(&select("h2"))
        .find(|heading| heading.text().collect::<String>().trim() == "About")
        .and_then(|heading| heading.next_sibling_element())
        .map(|body| body.text().collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let detail = |label| {
        document
            .select(&select("dt"))
            .find(|term| term.text().collect::<String>().trim() == label)
            .and_then(|term| term.next_sibling_element())
            .filter(|value| value.value().name() == "dd")
    };
    let detail_text = |label| {
        detail(label)
            .map(|value| value.text().collect::<String>().trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    let icon = field("/image")
        .and_then(|url| flatpark_media(url, "/icons/"))
        .or_else(|| {
            document
                .select(&select("main img[src]"))
                .filter_map(|img| img.attr("src"))
                .find_map(|url| flatpark_media(url, "/icons/"))
        });
    let mut screenshots = Vec::new();
    for url in document
        .select(&select("main figure img[src]"))
        .filter_map(|img| img.attr("src"))
        .filter_map(|url| flatpark_media(url, "/screenshots/"))
        .take(5)
    {
        if !screenshots.contains(&url) {
            screenshots.push(url);
        }
    }

    Some(ComponentMeta {
        kind: "desktop-application".into(),
        id: id.to_string(),
        name,
        summary,
        description,
        categories: field("/applicationCategory")
            .and_then(flatpark_category)
            .map(str::to_owned)
            .into_iter()
            .collect(),
        project_license: detail_text("License"),
        urls: detail("Website")
            .and_then(|value| value.select(&select("a[href]")).next())
            .and_then(|link| link.attr("href"))
            .and_then(|href| url::Url::parse(href).ok())
            .filter(|url| url.scheme() == "https")
            .map(|url| ("homepage".to_owned(), url.to_string()))
            .into_iter()
            .collect(),
        icons: icon.into_iter().collect(),
        screenshots,
        ..ComponentMeta::default()
    })
}

fn flatpark_media(value: &str, directory: &str) -> Option<String> {
    let origin = url::Url::parse(FLATPARK_ORIGIN).expect("valid FlatPark origin");
    let url = origin.join(value).ok()?;
    (url.origin() == origin.origin()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path().starts_with(directory))
    .then(|| url.to_string())
}

fn flatpark_category(label: &str) -> Option<&'static str> {
    match label {
        "Graphics & Design" => Some("Graphics"),
        "Audio & Video" | "Multimedia" => Some("AudioVideo"),
        "Communication" => Some("Communication"),
        "Development" => Some("Development"),
        "Education" => Some("Education"),
        "Games" => Some("Game"),
        "Internet" | "Network" => Some("Network"),
        "Office" | "Productivity" => Some("Office"),
        "Science" => Some("Science"),
        "System" => Some("System"),
        "Utilities" => Some("Utility"),
        _ => None,
    }
}

/// The part of `Install AniCraft on Linux — Flatpak | FlatPark` that is the name.
fn application_name(title: &str) -> Option<String> {
    let body = title.strip_prefix("Install ")?.split(" on Linux").next()?;
    let name = body.trim();
    (!name.is_empty() && name.len() < 80).then(|| name.to_string())
}

/// FlatPark's own sentence about the application, minus FlatPark's own clause.
fn marketing_stripped(description: &str) -> String {
    for marker in ["Flatpak. ", "FlatPark. ", "Flatpak — ", "FlatPark — "] {
        if let Some(at) = description.find(marker) {
            let tail = description[at + marker.len()..].trim();
            if !tail.is_empty() {
                return tail.to_string();
            }
        }
    }
    description.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatpark_listing_groups_the_app_and_limits_artwork_to_the_hub() {
        let app = flatpark_document(
            "org.example.Drawing",
            r#"
          <script type="application/ld+json">
            {"@type":"SoftwareApplication","name":"Drawing","description":"Draw pictures.",
             "applicationCategory":"Graphics & Design","image":"/icons/drawing.png"}
          </script>
          <main>
            <h2>About</h2><p>Draw with layers.</p>
            <figure><img src="/screenshots/drawing.png"></figure>
            <figure><img src="https://flatpark.org.evil.example/screenshots/drawing.png"></figure>
          </main>
        "#,
        )
        .unwrap();
        assert_eq!(app.name, "Drawing");
        assert_eq!(app.categories, ["Graphics"]);
        assert_eq!(app.icons, ["https://flatpark.org/icons/drawing.png"]);
        assert_eq!(
            app.screenshots,
            ["https://flatpark.org/screenshots/drawing.png"]
        );
    }

    #[test]
    fn flathub_metadata_wins_and_flatpark_fills_missing_fields() {
        let first = ComponentMeta {
            id: "org.example.Drawing".into(),
            name: "Flathub name".into(),
            ..Default::default()
        };
        let second = ComponentMeta {
            id: "org.example.drawing.desktop".into(),
            name: "FlatPark name".into(),
            categories: vec!["Graphics".into()],
            ..Default::default()
        };
        let rows = merge_metadata(flathub_media(vec![first]), vec![second]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Flathub name");
        assert_eq!(rows[0].categories, ["Graphics"]);
    }
}
