use std::{
    collections::BTreeMap,
    fs::File,
    path::{Path, PathBuf},
};

use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{DELETE_FILE, HEADERS_FILE, REDIRECTS_FILE, Summary, purrignore::IgnoreList};

pub type Headers = serde_json::Map<String, serde_json::Value>;

/// The server fills in the code of a rule that has none, so we have to do
/// the same to tell whether two rules differ.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Redirect {
    source: String,

    destination: String,

    #[serde(default = "default_redirect_code")]
    code: u16,
}

fn default_redirect_code() -> u16 {
    302
}

#[derive(Debug, Default, Deserialize)]
pub struct RemoteState {
    pub revision: String,

    pub headers: Headers,

    #[serde(default)]
    pub redirects: Vec<Redirect>,

    pub files: BTreeMap<String, RemoteFile>,
}

#[derive(Debug, Deserialize)]
#[serde(rename = "File")]
pub struct RemoteFile {
    hash: String,
}

impl RemoteState {
    pub fn hash(&self, path: &str) -> Option<&str> {
        self.files.get(path).map(|file| file.hash.as_str())
    }
}

#[derive(Default)]
pub struct LocalState {
    pub headers: Headers,
    pub redirects: Vec<Redirect>,
    pub files: BTreeMap<String, String>,
}

/// Hashes every file in the source directory that isn't ignored.
pub fn scan(source: &Path, ignore: &IgnoreList) -> anyhow::Result<LocalState> {
    let mut files = BTreeMap::new();
    let mut dirs = vec![PathBuf::new()];
    while let Some(dir) = dirs.pop() {
        let absolute = source.join(&dir);
        let entries = absolute
            .read_dir()
            .with_context(|| format!("read {}", absolute.display()))?;
        for entry in entries {
            let entry = entry?;
            let relative = dir.join(entry.file_name());
            let entry_path = entry.path();
            let is_dir = entry_path.is_dir();
            if ignore.ignores(&relative, is_dir) {
                continue;
            }
            if is_dir {
                dirs.push(relative);
                continue;
            }

            let path = relative
                .iter()
                .map(|part| part.to_str())
                .collect::<Option<Vec<_>>>()
                .with_context(|| format!("{} is not valid UTF-8", relative.display()))?
                .join("/");
            let mut hasher = blake3::Hasher::new();
            File::open(&entry_path)
                .and_then(|file| hasher.update_reader(file))
                .with_context(|| format!("read {}", entry_path.display()))?;
            files.insert(path, hasher.finalize().to_hex().to_string());
        }
    }

    ensure!(
        !files.contains_key(DELETE_FILE),
        "{DELETE_FILE} is a reserved name and can't be deployed"
    );
    Ok(LocalState {
        headers: take_settings(source, &mut files, HEADERS_FILE)?,
        redirects: take_settings(source, &mut files, REDIRECTS_FILE)?,
        files,
    })
}

/// Parses the header rules or the redirects, which are settings of the site
/// and not files of it. Without their file, a site has none of them.
fn take_settings<T: DeserializeOwned + Default>(
    source: &Path,
    files: &mut BTreeMap<String, String>,
    name: &str,
) -> anyhow::Result<T> {
    if files.remove(name).is_none() {
        return Ok(T::default());
    }
    let json = std::fs::read(source.join(name)).with_context(|| format!("read {name}"))?;
    serde_json::from_slice(&json).with_context(|| format!("{name} is invalid"))
}

/// Works out how to turn the remote state into the local one.
pub fn diff(local: &LocalState, remote: &RemoteState) -> Summary {
    Summary {
        uploaded: local
            .files
            .iter()
            .filter(|(path, hash)| remote.hash(path) != Some(*hash))
            .map(|(path, _)| path.clone())
            .collect(),
        deleted: remote
            .files
            .keys()
            .filter(|path| !local.files.contains_key(*path))
            .cloned()
            .collect(),
        headers_changed: local.headers != remote.headers,
        redirects_changed: local.redirects != remote.redirects,
    }
}
