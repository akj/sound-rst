//! `cargo fetch-upstream`: fetches the original SoundRTS (Python) at a
//! pinned commit into `vendor/soundrts-upstream`, then imports its game
//! data (rules, maps, sounds, translations) into `vendor/game-data`, which
//! is what the game and the tests read. The Python source is the reference
//! for the port. Safe to run again: run it after a change to
//! `src/original_names.txt`.
//!
//! The folder of the original holds plain files and no `.git` folder:
//! tools that clean up worktrees refuse to delete a nested repository.
//! `vendor/soundrts-upstream.commit` names the commit that the folder holds.
//!
//! The upstream source code is BSD 3-clause. The license of the game data
//! is not stated upstream, so the data stays out of this repository.

use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

use soundrts_import::{import_game, is_original_game, read_game};

const URL: &str = "https://github.com/soundmud/soundrts.git";

fn main() -> ExitCode {
    match fetch_and_import() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn fetch_and_import() -> Result<(), String> {
    // Asked when it runs: checkouts that share a build folder may share this
    // program.
    let krate =
        std::env::var_os("CARGO_MANIFEST_DIR").ok_or("run this as `cargo fetch-upstream`")?;
    let repo = Path::new(&krate).ancestors().nth(2);
    let repo = repo.ok_or("the importer is not in a checkout")?;
    // The game also downloads the data of this commit when it has none.
    let pin = repo.join("scripts/upstream-commit.txt");
    let commit =
        fs::read_to_string(&pin).map_err(|e| format!("cannot read {}: {e}", pin.display()))?;
    let commit = commit.trim();
    let vendor = repo.join("vendor");
    let cannot = |e| format!("cannot use {}: {e}", vendor.display());
    fs::create_dir_all(&vendor).map_err(cannot)?;
    // A second run waits for the first: the setup of a new worktree and the
    // person or agent who works in it may both start one.
    let lock = File::create(vendor.join("fetch-upstream.lock")).map_err(cannot)?;
    lock.lock().map_err(cannot)?;

    fetch(&vendor, URL, commit)?;
    let original = vendor.join("soundrts-upstream");
    println!(
        "SoundRTS upstream is ready at {} ({commit}).",
        original.display()
    );

    let data = vendor.join("game-data");
    let report = import_game(&read_game(&original)?, &data)?;
    for warning in &report.warnings {
        println!("{warning}");
    }
    println!("{} files written to {}.", report.files, data.display());
    println!("The imported game data is ready at {}.", data.display());
    Ok(())
}

/// Puts the files of `commit` of the repository `url` in
/// `<vendor>/soundrts-upstream`, unless they are there. They are fetched
/// into another folder and moved, and no commit is written down while they
/// are replaced, so a run that stops halfway is made good by the next.
fn fetch(vendor: &Path, url: &str, commit: &str) -> Result<(), String> {
    let target = vendor.join("soundrts-upstream");
    let stamp = vendor.join("soundrts-upstream.commit");
    let write_stamp =
        || fs::write(&stamp, commit).map_err(|e| format!("cannot write {}: {e}", stamp.display()));

    // T3 Code links a checkout into each new worktree while the main checkout
    // has a clone. It is used, and never replaced: it may hold someone's work.
    if target.join(".git").exists() {
        if git(&target, &["rev-parse", "HEAD"]).is_ok_and(|head| head == commit)
            && git(&target, &["status", "--porcelain"]).is_ok_and(|changes| changes.is_empty())
        {
            return write_stamp();
        }
        return Err(format!(
            "{} is a Git checkout that has changes, is broken, or is not at {commit}. This command \
             does not replace it. Fetch and check out that commit there. Or, if you need nothing \
             in it and `git worktree list` there shows no other worktree, delete the folder. \
             Then run this again.",
            target.display()
        ));
    }
    let partial = vendor.join("soundrts-upstream.partial");
    remove(&partial)?;
    let held = fs::read_to_string(&stamp).unwrap_or_default();
    if held.trim() == commit && is_original_game(&target) {
        return Ok(());
    }

    if let Err(e) = download(&partial, url, commit) {
        let _ = remove(&partial);
        return Err(e);
    }
    match fs::remove_file(&stamp) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            return Err(format!("cannot remove {}: {e}", stamp.display()));
        }
        _ => {}
    }
    remove(&target)?;
    fs::rename(&partial, &target).map_err(|e| format!("cannot make {}: {e}", target.display()))?;
    write_stamp()
}

/// Makes the folder `to` with the files of `commit`, without a `.git` folder.
fn download(to: &Path, url: &str, commit: &str) -> Result<(), String> {
    fs::create_dir(to).map_err(|e| format!("cannot make {}: {e}", to.display()))?;
    git(to, &["init", "--quiet"])?;
    // The files must be the same bytes on every machine, whatever Git's
    // line-end setting is there: tests compare against recorded hashes of
    // what the game computes from them.
    git(to, &["config", "core.autocrlf", "false"])?;
    git(to, &["fetch", "--quiet", "--depth", "1", url, commit])?;
    git(to, &["checkout", "--quiet", "--detach", "FETCH_HEAD"])?;
    remove(&to.join(".git"))?;
    if !is_original_game(to) {
        return Err(format!("commit {commit} of {url} is not the original game"));
    }
    Ok(())
}

/// Runs Git in `dir` and returns what it prints, trimmed.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        // Git sets these for its hooks. They would send the command to the
        // repository of the checkout.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !output.status.success() {
        return Err(format!("git {} failed: {}", args.join(" "), output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Removes a folder if it is there.
fn remove(dir: &Path) -> Result<(), String> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(format!("cannot remove {}: {e}", dir.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A repository with one commit that looks like the original's game,
    /// and that commit.
    fn upstream(dir: &Path, rules: &str) -> String {
        fs::create_dir_all(dir.join("res/ui")).unwrap();
        fs::write(dir.join("res/rules.txt"), rules).unwrap();
        fs::write(dir.join("res/ui/tts.txt"), "1 one\n").unwrap();
        git(dir, &["init", "--quiet"]).unwrap();
        git(dir, &["config", "core.autocrlf", "false"]).unwrap();
        git(dir, &["add", "."]).unwrap();
        let commit = "-c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm t";
        git(dir, &commit.split(' ').collect::<Vec<_>>()).unwrap();
        git(dir, &["rev-parse", "HEAD"]).unwrap()
    }

    #[test]
    fn the_original_is_plain_files_of_the_pinned_commit() {
        let dir = tempfile::tempdir().unwrap();
        let vendor = dir.path().join("vendor");
        let target = vendor.join("soundrts-upstream");
        let rules = || fs::read_to_string(target.join("res/rules.txt")).unwrap();
        let (one, two) = (dir.path().join("one"), dir.path().join("two"));
        // Both line ends stay as they are.
        let first = upstream(&one, "first\r\nrules\n");
        let second = upstream(&two, "second");

        // What a run that stopped halfway leaves behind.
        fs::create_dir_all(vendor.join("soundrts-upstream.partial/.git")).unwrap();

        fetch(&vendor, one.to_str().unwrap(), &first).unwrap();
        assert_eq!(rules(), "first\r\nrules\n");
        assert!(!target.join(".git").exists());

        // Nothing is fetched again: there is no such repository.
        fetch(&vendor, "nowhere", &first).unwrap();
        // A fetch that fails keeps what is there, and leaves no repository.
        assert!(fetch(&vendor, "nowhere", &second).is_err());
        assert!(!vendor.join("soundrts-upstream.partial").exists());
        assert_eq!(rules(), "first\r\nrules\n");
        // Another pin replaces the files.
        fetch(&vendor, two.to_str().unwrap(), &second).unwrap();
        assert_eq!(rules(), "second");
    }

    #[test]
    fn a_git_checkout_is_used_or_refused_and_never_replaced() {
        let vendor = tempfile::tempdir().unwrap();
        let checkout = vendor.path().join("soundrts-upstream");
        let head = upstream(&checkout, "rules");
        let stamp = vendor.path().join("soundrts-upstream.commit");

        fetch(vendor.path(), "nowhere", &head).unwrap();
        assert_eq!(fs::read_to_string(stamp).unwrap(), head);

        let other = "0".repeat(40);
        assert!(fetch(vendor.path(), "nowhere", &other).is_err());
        fs::write(checkout.join("res/rules.txt"), "my work").unwrap();
        assert!(fetch(vendor.path(), "nowhere", &head).is_err());
        let rules = fs::read_to_string(checkout.join("res/rules.txt")).unwrap();
        assert_eq!(rules, "my work");
    }
}
