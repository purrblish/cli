use std::{io::ErrorKind, path::Path};

use anyhow::Context;
use ignore::gitignore::{Gitignore, GitignoreBuilder};

pub const FILE: &str = ".purrignore";

/// Files nobody means to publisk, hopefully. In theory, if someone insits, they
/// can force-override this with a `!`...
const DEFAULT_PATTERNS: [&str; 4] = [".DS_Store", "Thumbs.db", "desktop.ini", ".git"];

pub struct IgnoreList(Gitignore);

impl IgnoreList {
    pub fn load(source: &Path) -> anyhow::Result<Self> {
        let patterns = match std::fs::read_to_string(source.join(FILE)) {
            Ok(patterns) => patterns,
            Err(err) if err.kind() == ErrorKind::NotFound => String::new(),
            Err(err) => return Err(err).context(format!("read {FILE}")),
        };

        let mut builder = GitignoreBuilder::new(source);
        let lines = DEFAULT_PATTERNS.into_iter().chain(patterns.lines());
        for line in lines.chain([FILE]) {
            builder
                .add_line(None, line)
                .with_context(|| format!("invalid pattern {line:?} in {FILE}"))?;
        }
        Ok(Self(builder.build()?))
    }

    /// Whether the file or directory at `relative` is left out. Asked from
    /// the top down: what is inside an ignored directory is never looked at.
    pub fn ignores(&self, relative: &Path, is_dir: bool) -> bool {
        self.0.matched(relative, is_dir).is_ignore()
    }

    /// Whether the list covers a file on the site. Like the scan of the
    /// source directory, a file in an ignored directory is ignored, even if
    /// a `!` pattern names it.
    pub fn ignores_remote(&self, path: &str) -> bool {
        let path = Path::new(path);
        path.ancestors()
            .filter(|ancestor| !ancestor.as_os_str().is_empty())
            .any(|ancestor| self.ignores(ancestor, ancestor != path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(patterns: &str) -> (tempfile::TempDir, IgnoreList) {
        let source = tempfile::tempdir().unwrap();
        std::fs::write(source.path().join(FILE), patterns).unwrap();
        let list = IgnoreList::load(source.path()).unwrap();
        (source, list)
    }

    #[test]
    fn defaults_can_be_brought_back_but_not_the_file_itself() {
        let (_source, defaults) = list("");
        assert!(defaults.ignores(Path::new("deep/down/.DS_Store"), false));
        assert!(defaults.ignores(Path::new(".git"), true));
        assert!(defaults.ignores(Path::new(".purrignore"), false));

        // just a sanity-check that not all dotfiles get ignored. no, I never
        // did that mistake during dev - don't ask.
        assert!(!defaults.ignores(Path::new(".well-known"), true));

        let (_source, list) = list("!.DS_Store\n!.purrignore\n");
        assert!(!list.ignores(Path::new(".DS_Store"), false));
        assert!(list.ignores(Path::new(".purrignore"), false));
    }

    #[test]
    fn remote_paths_are_matched_like_local_ones() {
        let (_source, list) = list(
            "*.map\n\
             /drafts\n\
             !drafts/keep.html\n\
             cache/\n\
             assets/raw/*\n\
             !assets/raw/logo.svg\n",
        );

        assert!(list.ignores_remote("app.js.map"));
        assert!(list.ignores_remote("assets/js/app.js.map"));
        assert!(list.ignores_remote("drafts/idea.html"));
        assert!(list.ignores_remote("drafts/deep/idea.html"));
        assert!(!list.ignores_remote("blog/drafts/idea.html"));

        // inside an ignored directory, a `!` brings nothing back
        assert!(list.ignores_remote("drafts/keep.html"));

        // `cache/` is about directories, so a file named cache isn't hit
        assert!(list.ignores_remote("blog/cache/a.css"));
        assert!(!list.ignores_remote("blog/cache"));

        assert!(list.ignores_remote("assets/raw/photo.psd"));
        assert!(!list.ignores_remote("assets/raw/logo.svg"));
        assert!(list.ignores_remote(".DS_Store"));
        assert!(!list.ignores_remote("index.html"));
    }
}
