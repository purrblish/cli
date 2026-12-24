mod archive;
mod batch;
mod compress;
mod purrignore;
mod site;
mod state;

use std::path::PathBuf;

use anyhow::Context;

use crate::{
    archive::archive,
    batch::plan,
    compress::{Variants, precompress},
    purrignore::IgnoreList,
    site::Site,
    state::{diff, scan},
};

const HEADERS_FILE: &str = "purrblish.headers.json";
const REDIRECTS_FILE: &str = "purrblish.redirects.json";
const DELETE_FILE: &str = "purrblish.delete.json";

const MIB: u64 = 1024 * 1024;

/// Syncs a directory to a site hosted by purrblish, pushing only the files
/// that changed.
#[derive(Default, clap::Parser)]
#[command(version, about)]
pub struct Options {
    /// URL of the site to deploy to, e.g. `https://example.com/`. Could also
    /// be the deploy host if set up by your host.
    #[arg(long, env = "PURRPUSH_URL")]
    pub url: String,

    /// One of the site's deploy passwords.
    #[arg(long, env = "PURRPUSH_PASSWORD", hide_env_values = true)]
    pub password: String,

    /// Directory whose contents the site should end up with. A `.purrignore`
    /// in it lists what to leave out, in the format of a `.gitignore`.
    #[arg(long, env = "PURRPUSH_SOURCE")]
    pub source: PathBuf,

    /// Files get compressed by default if compression makes sense. If you don't
    /// want this, set this to true to skip.
    #[arg(long, env = "PURRPUSH_SKIP_COMPRESSION")]
    pub skip_compression: bool,

    /// Split the push into uploads of at most this many mebibytes, for
    /// when it is larger than the server accepts in one go.
    #[arg(long, env = "PURRPUSH_MAX_BATCH", value_name = "MIB")]
    pub max_batch: Option<u64>,

    /// Don't actually make any changes.
    #[arg(long, env = "PURRPUSH_DRY_RUN")]
    pub dry_run: bool,
}

#[derive(Debug, Default, PartialEq)]
pub struct Summary {
    pub uploaded: Vec<String>,
    pub deleted: Vec<String>,
    pub headers_changed: bool,
    pub redirects_changed: bool,
}

impl Summary {
    pub fn is_noop(&self) -> bool {
        *self == Self::default()
    }
}

pub fn push(options: &Options) -> anyhow::Result<Summary> {
    println!("scanning local source files...");
    let ignore = IgnoreList::load(&options.source)?;
    let mut local = scan(&options.source, &ignore)?;

    println!("checking currently deployed files...");
    let site = Site::new(&options.url, &options.password);
    let deployed = site.state()?;
    let has_revision = deployed.is_some();

    let mut remote = deployed.unwrap_or_default();
    remote.files.retain(|path, _| !ignore.ignores_remote(path));

    let mut variants = if options.skip_compression {
        Variants::new()
    } else {
        println!("precompressing local files...");
        precompress(&options.source, &mut local, &remote)?
    };

    let summary = diff(&local, &remote);
    if summary.is_noop() {
        return Ok(summary);
    }

    println!("planning upload...");
    let max_bytes = match options.max_batch {
        Some(mib) => mib.saturating_mul(MIB),
        None => u64::MAX,
    };
    let batches = plan(&options.source, &local, &variants, &summary, max_bytes)?;
    if options.dry_run {
        return Ok(summary);
    }

    let mut revision = has_revision.then_some(remote.revision);
    drop(remote.files);
    for (sent, batch) in batches.iter().enumerate() {
        let deployed = archive(&options.source, &local, &mut variants, batch).and_then(|archive| {
            let bytes = archive.metadata()?.len();
            let size = if bytes < MIB {
                format!("{} KiB", bytes.div_ceil(1024))
            } else {
                format!("{:.1} MiB", bytes as f64 / MIB as f64)
            };
            if batches.len() > 1 {
                println!("uploading {size} ({} of {})...", sent + 1, batches.len());
            } else {
                println!("uploading {size}...");
            }
            site.deploy(archive, revision.as_deref())
        });

        revision = Some(match sent {
            0 => deployed?,
            _ => deployed.with_context(|| {
                format!(
                    "upload {} of {} failed, the ones before it are live; run again to finish",
                    sent + 1,
                    batches.len()
                )
            })?,
        });
    }
    Ok(summary)
}

fn extension(path: &str) -> &str {
    path.rsplit_once('.').map_or("", |(_, extension)| extension)
}
