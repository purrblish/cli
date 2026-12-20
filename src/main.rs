use clap::Parser;

use purrpush::{Options, push};

fn main() -> anyhow::Result<()> {
    let options = Options::parse();
    let summary = push(&options)?;

    for path in &summary.uploaded {
        println!("+ {path}");
    }
    for path in &summary.deleted {
        println!("- {path}");
    }
    if summary.headers_changed {
        println!("~ headers");
    }
    if summary.redirects_changed {
        println!("~ redirects");
    }

    if summary.is_noop() {
        println!("already up to date");
    } else {
        let (uploaded, deleted) = if options.dry_run {
            ("would upload", "would delete")
        } else {
            ("uploaded", "deleted")
        };
        println!(
            "{uploaded} {} files, {deleted} {}",
            summary.uploaded.len(),
            summary.deleted.len(),
        );
    }
    Ok(())
}
