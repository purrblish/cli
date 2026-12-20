use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::{Context, ensure};

use crate::{
    HEADERS_FILE, MIB, REDIRECTS_FILE, Summary, archive,
    compress::{self, Variants},
    extension,
    state::LocalState,
};

#[derive(Debug, Default)]
pub struct Batch<'a> {
    pub headers: bool,
    pub redirects: bool,
    pub deleted: Vec<&'a str>,
    pub uploaded: Vec<&'a str>,
    entry_bytes: u64,
    delete_bytes: u64,
}

impl<'a> Batch<'a> {
    fn upload(&mut self, path: &'a str, len: u64) {
        self.uploaded.push(path);
        self.entry_bytes += archive::entry_bytes(path, len);
    }

    fn delete(&mut self, path: &'a str) {
        let json = serde_json::to_string(path).expect("a string always serializes");
        self.deleted.push(path);
        // the bracket that opens the list, or the comma after the path
        // before this one...
        self.delete_bytes += 1 + json.len() as u64;
    }

    pub fn archive_bytes(&self) -> u64 {
        archive::archive_bytes(self.entry_bytes, self.delete_bytes)
    }

    fn archive_bytes_with(&self, other: &Self) -> u64 {
        archive::archive_bytes(
            self.entry_bytes + other.entry_bytes,
            self.delete_bytes + other.delete_bytes,
        )
    }

    fn absorb(&mut self, other: Self) {
        self.headers |= other.headers;
        self.redirects |= other.redirects;
        self.deleted.extend(other.deleted);
        self.uploaded.extend(other.uploaded);
        self.entry_bytes += other.entry_bytes;
        self.delete_bytes += other.delete_bytes;
    }
}

/// Splits the push into uploads whose archives are at most `max_bytes`
/// long. Each one goes live when it arrives, so they are put in an order
/// that keeps the site in one piece in between. This probably is compeltely
/// overengineered, and nobody will ever noticed this, but I had fun.
///
/// - Header rules go first, so that no new file is served without them.
/// - Pages go after the other files, because they link to them.
/// - Redirects and deletions go last. Until then, the pages that are live
///   may still link to what is about to go away.
pub fn plan<'a>(
    source: &Path,
    local: &LocalState,
    variants: &Variants,
    summary: &'a Summary,
    max_bytes: u64,
) -> anyhow::Result<Vec<Batch<'a>>> {
    // the server sends a precompressed variant with the `ETag` of the file
    // it belongs to. If a file went live next to variants of its previous
    // version, browsers would keep the old contents under the new `ETag`. we
    // have to make sure to keep them together, even if it's only a tiny time
    // period.
    let uploaded: BTreeSet<&str> = summary.uploaded.iter().map(String::as_str).collect();
    let owner = |path: &'a str| match path.strip_suffix(compress::SUFFIX) {
        Some(file) if uploaded.contains(file) => file,
        _ => path,
    };

    let mut files = BTreeMap::<&str, Batch>::new();
    for path in &summary.uploaded {
        let len = match variants.get(path) {
            Some(variant) => variant.len() as u64,
            None => {
                let metadata = source.join(path).metadata();
                metadata.with_context(|| format!("read {path}"))?.len()
            }
        };
        files.entry(owner(path)).or_default().upload(path, len);
    }
    let mut deleted = Vec::new();
    for path in &summary.deleted {
        match files.get_mut(owner(path)) {
            Some(file) => file.delete(path),
            None => deleted.push(path.as_str()),
        }
    }

    // things that have to stay together
    let mut units = Vec::new();
    if summary.headers_changed {
        let len = serde_json::to_vec(&local.headers)?.len() as u64;
        let rules = Batch {
            headers: true,
            entry_bytes: archive::entry_bytes(HEADERS_FILE, len),
            ..Batch::default()
        };
        units.push((HEADERS_FILE.to_owned(), rules));
    }
    let (pages, others): (Vec<_>, Vec<_>) = files.into_iter().partition(|(path, _)| is_page(path));
    for (path, file) in others.into_iter().chain(pages) {
        let name = match file.uploaded.len() {
            1 => path.to_owned(),
            _ => format!("{path} with its compressed variant"),
        };
        units.push((name, file));
    }
    if summary.redirects_changed {
        let len = serde_json::to_vec(&local.redirects)?.len() as u64;
        let rules = Batch {
            redirects: true,
            entry_bytes: archive::entry_bytes(REDIRECTS_FILE, len),
            ..Batch::default()
        };
        units.push((REDIRECTS_FILE.to_owned(), rules));
    }
    for path in deleted {
        let mut deletion = Batch::default();
        deletion.delete(path);
        units.push((format!("the deletion of {path}"), deletion));
    }

    let mut batches = Vec::<Batch>::new();
    for (name, unit) in units {
        let bytes = unit.archive_bytes();
        ensure!(
            bytes <= max_bytes,
            "{name} takes an upload of {bytes} bytes, which is more than the {} MiB allowed",
            max_bytes / MIB
        );
        match batches.last_mut() {
            Some(batch) if batch.archive_bytes_with(&unit) <= max_bytes => batch.absorb(unit),
            _ => batches.push(unit),
        }
    }
    Ok(batches)
}

fn is_page(path: &str) -> bool {
    let extension = extension(path);
    extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
}
