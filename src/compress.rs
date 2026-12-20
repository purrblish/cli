use std::{
    collections::BTreeMap,
    io::{self, Write},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

use anyhow::Context;

use crate::{
    extension,
    state::{LocalState, RemoteState},
};

/// What the name of a variant has after the name of its file.
pub const SUFFIX: &str = ".br";

/// Below this, a file fits into a single packet either way.
const MIN_SIZE: usize = 1024;

/// Extensions of files that are mostly text, and so get a lot smaller. This is
/// not at all comprehensive, but users can always just run their own compression
/// if they insist...
const COMPRESSIBLE: &[&str] = &[
    "atom",
    "cjs",
    "css",
    "csv",
    "eot",
    "frag",
    "glsl",
    "gltf",
    "htm",
    "html",
    "ico",
    "ics",
    "js",
    "json",
    "jsonld",
    "jsx",
    "less",
    "map",
    "markdown",
    "md",
    "mjs",
    "mtl",
    "obj",
    "otf",
    "rss",
    "rtf",
    "sass",
    "scss",
    "srt",
    "svg",
    "toml",
    "ts",
    "tsv",
    "tsx",
    "ttf",
    "txt",
    "vcf",
    "vert",
    "vtt",
    "wasm",
    "webmanifest",
    "wgsl",
    "xml",
    "yaml",
    "yml",
];

/// Precompressed variants made for this push, by the path they are deployed
/// at.
pub type Variants = BTreeMap<String, Vec<u8>>;

/// Adds the precompressed variants of the local files to the local state,
/// e.g. `index.html.br` for `index.html`. A variant the server already has,
/// of a file that hasn't changed, is still good and only gets listed.
pub fn precompress(
    source: &Path,
    local: &mut LocalState,
    remote: &RemoteState,
) -> anyhow::Result<Variants> {
    let mut jobs = Vec::new();
    let mut up_to_date = Vec::new();
    for (path, hash) in &local.files {
        if !is_compressible(path) {
            continue;
        }
        let variant = format!("{path}{SUFFIX}");
        // A site that brings its own variant knows best.
        if local.files.contains_key(&variant) {
            continue;
        }
        let unchanged = remote.hash(path) == Some(hash);
        match remote.hash(&variant) {
            Some(hash) if unchanged => up_to_date.push((variant, hash.to_owned())),
            _ => jobs.push((path.as_str(), variant)),
        }
    }

    let variants = compress_all(source, &jobs)?;
    for (variant, compressed) in &variants {
        let hash = blake3::hash(compressed).to_hex().to_string();
        local.files.insert(variant.clone(), hash);
    }
    local.files.extend(up_to_date);
    Ok(variants)
}

/// Makes the variants that are worth having, on every core. A job is the
/// path of a file and the one of its variant.
fn compress_all(source: &Path, jobs: &[(&str, String)]) -> anyhow::Result<Variants> {
    let next_job = AtomicUsize::new(0);
    let work = || {
        let mut made = Variants::new();
        while let Some((path, variant)) = jobs.get(next_job.fetch_add(1, Ordering::Relaxed)) {
            let original =
                std::fs::read(source.join(path)).with_context(|| format!("read {path}"))?;
            if original.len() < MIN_SIZE {
                continue;
            }
            let compressed = compress(&original).with_context(|| format!("compress {path}"))?;
            if compressed.len() < original.len() {
                made.insert(variant.clone(), compressed);
            }
        }
        anyhow::Ok(made)
    };

    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(jobs.len());
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..workers).map(|_| scope.spawn(work)).collect();
        let mut variants = Variants::new();
        for worker in workers {
            variants.extend(worker.join().expect("compression must not panic")?);
        }
        Ok(variants)
    })
}

fn is_compressible(path: &str) -> bool {
    let extension = extension(path);
    COMPRESSIBLE
        .iter()
        .any(|compressible| extension.eq_ignore_ascii_case(compressible))
}

fn compress(data: &[u8]) -> io::Result<Vec<u8>> {
    // quality 11 and this window size is the biggest browsers kinda have to
    // accept, and everything else would be a waste anyway
    let mut encoder = brotli::CompressorWriter::new(Vec::new(), 4096, 11, 24);
    encoder.write_all(data)?;
    Ok(encoder.into_inner())
}
