use std::{
    fs::File,
    io::{Read, Seek, Write},
    path::Path,
};

use anyhow::Context;

use crate::{
    DELETE_FILE, HEADERS_FILE, REDIRECTS_FILE, batch::Batch, compress::Variants, state::LocalState,
};

/// Tar archives are made of blocks of this size.
const TAR_BLOCK: u64 = 512;

/// The longest name that fits into the header of a tar entry.
const TAR_NAME_BYTES: usize = 100;

/// What a file takes up in a tar archive: a header, and the contents padded
/// to whole blocks. A name that is too long for the header gets an entry of
/// its own in front.
pub fn entry_bytes(name: &str, len: u64) -> u64 {
    let long_name = if name.len() > TAR_NAME_BYTES {
        // The name is stored with a NUL at its end.
        TAR_BLOCK + (name.len() as u64 + 1).next_multiple_of(TAR_BLOCK)
    } else {
        0
    };
    long_name + TAR_BLOCK + len.next_multiple_of(TAR_BLOCK)
}

/// Size of an archive whose entries take up `entry_bytes`, plus a list of
/// deleted paths that is `delete_bytes` long without the bracket that
/// closes it.
pub fn archive_bytes(entry_bytes: u64, delete_bytes: u64) -> u64 {
    let delete_file = match delete_bytes {
        0 => 0,
        _ => self::entry_bytes(DELETE_FILE, delete_bytes + 1),
    };
    // Two empty blocks mark the end of an archive.
    entry_bytes + delete_file + 2 * TAR_BLOCK
}

/// Packs a batch into a tar archive. It goes into a temporary file, so that
/// a push doesn't have to fit into memory.
pub fn archive(
    source: &Path,
    local: &LocalState,
    variants: &mut Variants,
    batch: &Batch,
) -> anyhow::Result<File> {
    let mut tar = tar::Builder::new(tempfile::tempfile().context("create temporary file")?);

    let mut append = |name: &str, size: u64, contents: &mut dyn Read| {
        let mut header = tar::Header::new_gnu();
        header.set_size(size);
        header.set_mode(0o644);
        tar.append_data(&mut header, name, contents)
            .with_context(|| format!("pack {name}"))
    };

    if batch.headers {
        let json = serde_json::to_vec(&local.headers)?;
        append(HEADERS_FILE, json.len() as u64, &mut json.as_slice())?;
    }
    if batch.redirects {
        let json = serde_json::to_vec(&local.redirects)?;
        append(REDIRECTS_FILE, json.len() as u64, &mut json.as_slice())?;
    }
    if !batch.deleted.is_empty() {
        let json = serde_json::to_vec(&batch.deleted)?;
        append(DELETE_FILE, json.len() as u64, &mut json.as_slice())?;
    }
    for &path in &batch.uploaded {
        if let Some(variant) = variants.remove(path) {
            append(path, variant.len() as u64, &mut variant.as_slice())?;
        } else {
            let mut file = File::open(source.join(path)).with_context(|| format!("open {path}"))?;
            append(path, file.metadata()?.len(), &mut file)?;
        }
    }

    let mut archive = tar.into_inner().context("finish archive")?;
    archive.flush()?;
    archive.rewind()?;
    Ok(archive)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Summary, batch::plan};

    /// The sizes that batches are planned with have to be the ones the
    /// archives end up with.
    #[test]
    fn planned_archive_sizes_are_exact() {
        let source = tempfile::tempdir().unwrap();
        // A path of the given length, made of short parts.
        let long_name = |len: usize| {
            let mut path = "dir/".repeat((len - 5) / 4);
            path.push_str(&"n".repeat(len - 4 - path.len()));
            path + ".txt"
        };
        let files = [
            ("empty.txt".to_owned(), 0),
            ("one-block.txt".to_owned(), 512),
            ("a-bit-more.txt".to_owned(), 513),
            // longest name that fits into a header, and the first that doesn't
            (long_name(100), 10),
            (long_name(101), 10),
            (long_name(600), 10),
        ];
        for (path, len) in &files {
            assert!(path.len() > 4, "{path}");
            let path = source.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![b'x'; *len]).unwrap();
        }

        let mut local = LocalState::default();
        local
            .headers
            .insert("*".into(), serde_json::json!({ "x-cat": "meow" }));
        let summary = Summary {
            uploaded: files.into_iter().map(|(path, _)| path).collect(),
            deleted: vec![
                "gone.txt".into(),
                "said \"gone\".txt".into(),
                "weg/für immer.txt".into(),
            ],
            headers_changed: true,
            redirects_changed: true,
        };

        for max_bytes in [u64::MAX, 4096] {
            let batches =
                plan(source.path(), &local, &Variants::new(), &summary, max_bytes).unwrap();
            assert_eq!(batches.len() > 1, max_bytes == 4096);
            for batch in &batches {
                let archive = archive(source.path(), &local, &mut Variants::new(), batch).unwrap();
                assert_eq!(
                    archive.metadata().unwrap().len(),
                    batch.archive_bytes(),
                    "{batch:?}"
                );
            }
        }
    }
}
