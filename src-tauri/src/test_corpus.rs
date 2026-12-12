use std::path::{Path, PathBuf};

/// Finds a corpus root that contains `marker`. `env_var` names the root when
/// set. Otherwise `beside_checkout` is resolved against the directory that
/// holds the main checkout.
///
/// A missing corpus returns `None` so the test can skip. With
/// `FRAMEFORGE_REQUIRE_CORPUS=1` it panics, so a run meant to exercise the
/// corpus cannot pass without it.
pub(crate) fn find(env_var: &str, beside_checkout: &str, marker: &str) -> Option<PathBuf> {
    let root = match std::env::var_os(env_var) {
        Some(dir) => PathBuf::from(dir),
        None => {
            let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
            let checkout = main_checkout(crate_dir).unwrap_or_else(|| crate_dir.join(".."));
            checkout.join("..").join(beside_checkout)
        }
    };
    if root.join(marker).exists() {
        return Some(root);
    }
    let missing = format!(
        "no corpus at {} (looked for {marker}; set {env_var} to its location)",
        root.display()
    );
    if std::env::var("FRAMEFORGE_REQUIRE_CORPUS").as_deref() == Ok("1") {
        panic!("{missing}, and FRAMEFORGE_REQUIRE_CORPUS=1 requires it");
    }
    eprintln!("skipping: {missing}");
    None
}

/// Every worktree shares the main checkout's git dir, so its parent is the
/// main checkout wherever `from` sits.
fn main_checkout(from: &Path) -> Option<PathBuf> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(from)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let common_dir = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim_end());
    common_dir.parent().map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?} failed");
    }

    #[test]
    fn a_worktree_resolves_to_its_main_checkout() {
        let root = tempfile::tempdir().unwrap();
        let main = root.path().join("main");
        std::fs::create_dir(&main).unwrap();
        git(&main, &["init", "-q"]);
        git(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git(&main, &["worktree", "add", "-q", "nested/wt"]);

        let found = main_checkout(&main.join("nested/wt")).expect("inside a repository");
        assert_eq!(found.canonicalize().unwrap(), main.canonicalize().unwrap());
        let found = main_checkout(&main).expect("inside a repository");
        assert_eq!(found.canonicalize().unwrap(), main.canonicalize().unwrap());
    }

    #[test]
    fn outside_a_repository_there_is_no_checkout() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(main_checkout(dir.path()), None);
    }
}
