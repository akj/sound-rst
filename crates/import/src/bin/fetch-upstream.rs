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
use std::process::{Command, ExitCode};

use soundrts_import::{import_game, is_original_game};

const URL: &str = "https://github.com/soundmud/soundrts.git";

/// The game also downloads the data of this commit when it has none.
const COMMIT: &str = include_str!("../../../../scripts/upstream-commit.txt").trim_ascii();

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
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .ok_or("the importer is not in a checkout")?;
    let vendor = repo.join("vendor");
    let cannot = |e| format!("cannot use {}: {e}", vendor.display());
    fs::create_dir_all(&vendor).map_err(cannot)?;
    // A second run waits for the first: the setup of a new worktree and the
    // person or agent who works in it may both start one.
    let lock = File::create(vendor.join("fetch-upstream.lock")).map_err(cannot)?;
    lock.lock().map_err(cannot)?;

    fetch(&vendor, URL, COMMIT)?;
    let original = vendor.join("soundrts-upstream");
    println!(
        "SoundRTS upstream is ready at {} ({COMMIT}).",
        original.display()
    );

    let data = vendor.join("game-data");
    let report = import_game(&original, &data)?;
    for warning in &report.warnings {
        println!("{warning}");
    }
    println!("{} files written to {}.", report.files, data.display());
    println!("The imported game data is ready at {}.", data.display());
    Ok(())
}

/// Puts the files of `commit` of the repository `url` in
/// `<vendor>/soundrts-upstream`, unless they are there. They are fetched
/// into another folder and moved, and the commit is written down last, so a
/// run that stops halfway is made good by the next.
fn fetch(vendor: &Path, url: &str, commit: &str) -> Result<(), String> {
    let target = vendor.join("soundrts-upstream");
    let stamp = vendor.join("soundrts-upstream.commit");
    let held = fs::read_to_string(&stamp).unwrap_or_default();
    if held.trim() == commit && is_original_game(&target) {
        return Ok(());
    }
    // In a linked worktree `.git` is a file. A folder is a whole repository,
    // which other worktrees may need.
    if target.join(".git").is_dir() {
        return Err(format!(
            "{} is a Git clone, which this command does not replace. If `git worktree list` \
             there shows no other worktree that you need, delete the folder and run this again.",
            target.display()
        ));
    }

    let partial = vendor.join("soundrts-upstream.partial");
    remove(&partial)?;
    fs::create_dir(&partial).map_err(|e| format!("cannot make {}: {e}", partial.display()))?;
    git(&partial, &["init", "--quiet"])?;
    // The files must be the same bytes on every machine, whatever Git's
    // line-end setting is there: tests compare against recorded hashes of
    // what the game computes from them.
    git(&partial, &["config", "core.autocrlf", "false"])?;
    git(&partial, &["fetch", "--quiet", "--depth", "1", url, commit])?;
    git(&partial, &["checkout", "--quiet", "--detach", "FETCH_HEAD"])?;
    remove(&partial.join(".git"))?;
    if !is_original_game(&partial) {
        return Err(format!("commit {commit} of {url} is not the original game"));
    }

    remove(&target)?;
    fs::rename(&partial, &target).map_err(|e| format!("cannot make {}: {e}", target.display()))?;
    fs::write(&stamp, commit).map_err(|e| format!("cannot write {}: {e}", stamp.display()))
}

/// Runs Git in `dir`.
fn git(dir: &Path, args: &[&str]) -> Result<(), String> {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        // Git sets these for its hooks. They would send the command to the
        // repository of the checkout.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !status.success() {
        return Err(format!("git {} failed: {status}", args.join(" ")));
    }
    Ok(())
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
        let head = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir)
            .output()
            .unwrap();
        String::from_utf8(head.stdout).unwrap().trim().to_owned()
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

        // What a run that stopped halfway, and the checkout that T3 Code
        // makes in a new worktree, leave behind.
        fs::create_dir_all(vendor.join("soundrts-upstream.partial/.git")).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join(".git"), "gitdir: elsewhere").unwrap();

        fetch(&vendor, one.to_str().unwrap(), &first).unwrap();
        assert_eq!(rules(), "first\r\nrules\n");
        assert!(!target.join(".git").exists());
        assert!(!vendor.join("soundrts-upstream.partial").exists());

        // Nothing is fetched again: there is no such repository.
        fetch(&vendor, "nowhere", &first).unwrap();
        // A fetch that fails keeps what is there.
        assert!(fetch(&vendor, "nowhere", &second).is_err());
        assert_eq!(rules(), "first\r\nrules\n");
        // Another pin replaces the files.
        fetch(&vendor, two.to_str().unwrap(), &second).unwrap();
        assert_eq!(rules(), "second");
    }

    #[test]
    fn a_whole_clone_is_not_deleted() {
        let vendor = tempfile::tempdir().unwrap();
        let clone = vendor.path().join("soundrts-upstream");
        let head = upstream(&clone, "rules");
        let error = fetch(vendor.path(), "nowhere", &head).unwrap_err();
        assert!(error.contains("is a Git clone"), "{error}");
        assert!(clone.join(".git/HEAD").exists());
    }
}
