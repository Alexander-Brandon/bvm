//! Consent to automatic language-server execution, for a repository or, outside one, the
//! server's exact root.
//! This is not an OS sandbox: a trusted server runs with the user's permissions.
use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// A folder's device, inode and birth time. An inode alone isn't enough: ext4 soon gives
/// a deleted folder's to a new one. The time is `None` where the filesystem has none.
type Identity = (u64, u64, Option<u64>);

#[derive(Default)]
pub struct WorkspaceTrust {
    dir: Option<PathBuf>,
    session: HashMap<PathBuf, Identity>,
    denied: HashSet<PathBuf>,
    pub(crate) pending: Option<PathBuf>,
    pending_identity: Option<Identity>,
    pub(crate) presented: bool,
    /// Whether Enter trusts it. The question starts on the safe answer.
    pub(crate) yes: bool,
    pub(crate) restricted: Option<PathBuf>,
}

fn identity(root: &Path) -> Option<Identity> {
    let m = std::fs::metadata(root).ok()?;
    let born = m
        .created()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    m.is_dir()
        .then_some((m.dev(), m.ino(), born.map(|t| t.as_nanos() as u64)))
}

/// What is asked about for a server that runs in `root`: the repository it is in, as a
/// server for one package of it reads the others too. A repository that holds the home
/// folder, for dotfiles say, would take in everything and doesn't count.
pub fn scope(root: &Path) -> PathBuf {
    repository(root).unwrap_or_else(|| root.to_path_buf())
}

/// Nearest real repository boundary. A dotfiles repository at the home
/// folder (or above it) is not an LSP workspace boundary.
pub(crate) fn repository(path: &Path) -> Option<PathBuf> {
    repository_in(path, home().as_deref())
}

pub(crate) fn home() -> Option<PathBuf> {
    Path::new(&std::env::var_os("HOME")?).canonicalize().ok()
}

fn repository_in(path: &Path, home: Option<&Path>) -> Option<PathBuf> {
    path.ancestors()
        .find(|d| d.join(".git").exists() && d.parent().is_some() && !home.is_some_and(|h| h.starts_with(d)))
        .map(Path::to_path_buf)
}

#[cfg(test)]
fn scope_in(root: &Path, home: Option<&Path>) -> PathBuf {
    repository_in(root, home).unwrap_or_else(|| root.to_path_buf())
}

impl WorkspaceTrust {
    pub fn set_dir(&mut self, dir: Option<PathBuf>) {
        self.dir = dir;
    }

    /// Named after the path alone, so that taking trust back always finds it. Device numbers
    /// don't last: Btrfs gives out new ones when it is mounted.
    fn entry(&self, root: &Path) -> Option<PathBuf> {
        let name = crate::undo::hash_bytes(root.as_os_str().as_encoded_bytes());
        Some(self.dir.as_ref()?.join(format!("{name:016x}.json")))
    }

    pub fn trusted(&self, root: &Path) -> bool {
        if self.denied.contains(root) {
            return false;
        }
        let Some(id) = identity(root) else {
            return false;
        };
        if self.session.get(root) == Some(&id) {
            return true;
        }
        // Another folder put in its place since has another inode or birth time.
        self.entry(root)
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<(PathBuf, u64, Option<u64>)>(&b).ok())
            .is_some_and(|saved| saved == (root.to_path_buf(), id.1, id.2))
    }

    pub(crate) fn reset_prompt(&mut self) {
        self.pending = None;
        self.pending_identity = None;
        self.presented = false;
        self.yes = false;
        self.restricted = None;
    }

    /// Leaves the question for `:lsp trust`, and returns what it was about.
    pub(crate) fn defer(&mut self) -> Option<PathBuf> {
        let root = self.pending.take()?;
        self.denied.insert(root.clone());
        Some(root)
    }

    /// Called before even spawning or reusing the server, never after initialize.
    pub(crate) fn allow(&mut self, root: &Path) -> bool {
        if self.trusted(root) {
            return true;
        }
        self.restricted = Some(root.to_path_buf());
        if !self.denied.contains(root) {
            self.pending = Some(root.to_path_buf());
            self.pending_identity = identity(root);
        }
        false
    }

    pub(crate) fn answer(&mut self, yes: bool) -> Option<std::io::Result<()>> {
        if yes && !self.presented {
            return None;
        }
        let root = self.pending.take()?;
        if yes {
            if identity(&root) != self.pending_identity || root.canonicalize().ok().as_ref() != Some(&root) {
                return Some(Err(std::io::Error::other("workspace changed; review it again")));
            }
            Some(self.grant(&root))
        } else {
            Some(self.deny(&root))
        }
    }

    /// A caller issuing an explicit consent decision should use the canonical root.
    /// Failure to save still grants trust for this editor session only.
    pub fn grant(&mut self, root: &Path) -> std::io::Result<()> {
        let root = root.canonicalize()?;
        let id = identity(&root).ok_or_else(|| std::io::Error::other("workspace is not a directory"))?;
        self.denied.remove(&root);
        self.session.insert(root.clone(), id);
        if let Some(p) = self.entry(&root) {
            crate::fsutil::private_dir(p.parent().expect("trust directory"))?;
            let data = serde_json::to_vec(&(&root, id.1, id.2)).map_err(std::io::Error::other)?;
            crate::fsutil::write_file(&p, &data)?;
        }
        Ok(())
    }

    pub(crate) fn deny(&mut self, root: &Path) -> std::io::Result<()> {
        self.denied.insert(root.to_path_buf());
        self.session.remove(root);
        if let Some(p) = self.entry(root) {
            match std::fs::remove_file(p) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) fn ask_again(&mut self, root: &Path) {
        self.denied.remove(root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repository_is_one_answer_but_not_the_home_folder() {
        let home = std::env::temp_dir().join(format!("mmte-scope-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        for d in [
            "src/app/.git",
            "src/app/crates/a",
            "src/app/vendor/b/.git",
            "Downloads/c",
        ] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        let scope = |d: &str| scope_in(&home.join(d), Some(&home));
        assert_eq!(scope("src/app/crates/a"), home.join("src/app"));
        assert_eq!(scope("src/app/vendor/b"), home.join("src/app/vendor/b"));
        // Dotfiles kept in Git: a download isn't a part of them.
        std::fs::create_dir(home.join(".git")).unwrap();
        assert_eq!(scope("Downloads/c"), home.join("Downloads/c"));
        assert_eq!(repository_in(&home.join("Downloads/c"), Some(&home)), None);
        assert_eq!(
            repository_in(&home.join("src/app/crates/a"), Some(&home)),
            Some(home.join("src/app"))
        );
        assert_eq!(scope("src/app/crates/a"), home.join("src/app"));
        std::fs::remove_dir_all(home).unwrap();
    }
}
