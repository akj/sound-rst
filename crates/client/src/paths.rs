//! Where the game data and the player's files live.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::string_slice,
    clippy::arithmetic_side_effects
)]

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::log::Log;

/// The file whose presence marks a directory as the game root.
const ROOT_MARKER: &str = "res/rules.txt";

/// The name of the folder of the program's own data, next to the program.
const PROGRAM_DATA: &str = "data";

/// The game root could not be found, or the given one holds no game data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootError {
    pub tried: Vec<PathBuf>,
}

impl fmt::Display for RootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "SoundRTS cannot find its game data (the folder that holds res/rules.txt and \
             import.txt)."
        )?;
        for path in &self.tried {
            if soundrts_import::is_original_game(path) {
                writeln!(
                    f,
                    "  {} holds the files of the original game, which the game imports before \
                     it reads them. Run: soundrts --import \"{}\" <a new folder>",
                    path.display(),
                    path.display()
                )?;
            } else if path.join(ROOT_MARKER).is_file() {
                writeln!(
                    f,
                    "  {} holds game data that another version of the game imported. Import \
                     the original game again.",
                    path.display()
                )?;
            } else {
                writeln!(f, "  not found in: {}", path.display())?;
            }
        }
        write!(
            f,
            "To download it, run: soundrts --fetch-data\n\
             Or pass --root <folder>, or set the SOUNDRTS_ROOT environment variable, or put the \
             res, mods and single folders and import.txt next to the program. In a development \
             checkout, run `cargo fetch-upstream`, then use --root vendor/game-data."
        )
    }
}

impl std::error::Error for RootError {}

/// Whether `dir` holds the game data: the rules, as this program's
/// importer wrote them.
pub fn is_root(dir: &Path) -> bool {
    dir.join(ROOT_MARKER).is_file() && soundrts_import::is_imported(dir)
}

/// Finds the game root: `--root`, else `SOUNDRTS_ROOT`, else the
/// executable's folder, else the current folder, else the downloaded data
/// (`fetched`). An explicitly given folder must hold the game data too.
pub fn find_root(
    cli: Option<&Path>,
    env: Option<OsString>,
    exe_dir: Option<&Path>,
    cwd: &Path,
    fetched: Option<&Path>,
) -> Result<PathBuf, RootError> {
    let explicit = cli
        .map(Path::to_path_buf)
        .or_else(|| env.filter(|v| !v.is_empty()).map(PathBuf::from));
    if let Some(dir) = explicit {
        let dir = if dir.is_absolute() {
            dir
        } else {
            cwd.join(dir)
        };
        // The path is handed to other programs (the file manager), which
        // need the platform's own separators.
        let dir = std::path::absolute(&dir).unwrap_or(dir);
        return if is_root(&dir) {
            Ok(dir)
        } else {
            Err(RootError { tried: vec![dir] })
        };
    }
    let mut tried = Vec::new();
    for dir in exe_dir.into_iter().chain([cwd]).chain(fetched) {
        if is_root(dir) {
            return Ok(dir.to_path_buf());
        }
        tried.push(dir.to_path_buf());
    }
    Err(RootError { tried })
}

/// The folder of the program's own data, a package that comes with the
/// program: `data` next to the executable, else the checkout's `data`
/// folder (`checkout`), which `cargo run` and the tests find. `None` when
/// neither exists.
pub fn find_program_data(exe_dir: Option<&Path>, checkout: Option<&Path>) -> Option<PathBuf> {
    exe_dir
        .map(|dir| dir.join(PROGRAM_DATA))
        .into_iter()
        .chain(checkout.map(Path::to_path_buf))
        .find(|dir| dir.is_dir())
}

/// The checkout's `data` folder, where the program was built.
fn checkout_program_data() -> Option<PathBuf> {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2)?;
    Some(repo.join(PROGRAM_DATA))
}

/// [`find_program_data`] for this program. The tests find the checkout's.
pub fn program_data_from_environment() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    let exe_dir = exe.as_deref().and_then(Path::parent);
    find_program_data(exe_dir, checkout_program_data().as_deref())
}

/// The player's folder outside the game root: `%APPDATA%\SoundRTS`, else
/// `~/.SoundRTS`. It also holds the downloaded game data.
pub fn player_dir(appdata: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    appdata
        .map(|a| PathBuf::from(a).join("SoundRTS"))
        .or_else(|| home.map(|h| PathBuf::from(h).join(".SoundRTS")))
}

/// Whether the process names its game root, by `--root` or
/// `SOUNDRTS_ROOT`, as [`find_root`] reads them.
pub fn root_is_explicit(cli: Option<&Path>) -> bool {
    cli.is_some() || std::env::var_os("SOUNDRTS_ROOT").is_some_and(|v| !v.is_empty())
}

/// [`player_dir`] from the process environment.
pub fn player_dir_from_environment() -> Option<PathBuf> {
    player_dir(std::env::var_os("APPDATA"), std::env::var_os("HOME"))
}

/// The player's folder: `<root>/user` if it exists, else
/// `%APPDATA%\SoundRTS`, else `~/.SoundRTS`, else `<root>/user`.
pub fn find_user_dir(root: &Path, appdata: Option<OsString>, home: Option<OsString>) -> PathBuf {
    let local = root.join("user");
    if local.exists() {
        local
    } else {
        player_dir(appdata, home).unwrap_or(local)
    }
}

/// The game root, the program's own data and the player's folder, with the
/// files inside them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    pub root: PathBuf,
    /// The package that comes with the program, if found (see
    /// [`find_program_data`]).
    pub program_data: Option<PathBuf>,
    pub user: PathBuf,
}

impl Paths {
    /// Finds the folders from the process environment.
    pub fn from_environment(cli_root: Option<&Path>) -> Result<Paths, RootError> {
        let cwd = std::env::current_dir().unwrap_or_default();
        let exe = std::env::current_exe().ok();
        let exe_dir = exe.as_deref().and_then(Path::parent);
        let fetched = player_dir_from_environment().map(|p| crate::upstream::data_dir(&p));
        let root = find_root(
            cli_root,
            std::env::var_os("SOUNDRTS_ROOT"),
            exe_dir,
            &cwd,
            fetched.as_deref(),
        )?;
        let program_data = program_data_from_environment();
        let user = find_user_dir(&root, std::env::var_os("APPDATA"), std::env::var_os("HOME"));
        Ok(Paths {
            root,
            program_data,
            user,
        })
    }

    pub fn tmp(&self) -> PathBuf {
        self.user.join("tmp")
    }
    /// The records of games a player can listen to: the last finished
    /// games, those kept, and any a player puts there (see
    /// [`crate::saves`]).
    pub fn records(&self) -> PathBuf {
        self.user.join("records")
    }
    /// The saved games (see [`crate::saves`]).
    pub fn saves(&self) -> PathBuf {
        self.user.join("saves")
    }
    pub fn downloaded(&self) -> PathBuf {
        self.user.join("downloaded")
    }
    pub fn client_log(&self) -> PathBuf {
        self.tmp().join("client.log")
    }
    pub fn settings_file(&self) -> PathBuf {
        self.user.join("settings.toml")
    }
    pub fn campaigns_config(&self) -> PathBuf {
        self.user.join("campaigns.ini")
    }
    pub fn custom_bindings(&self) -> PathBuf {
        self.user.join("bindings.txt")
    }

    /// Creates the player's folders, as the game expects them. A folder
    /// that cannot be made is reported and skipped.
    pub fn create_user_folders(&self, log: &Log) {
        let downloaded = self.downloaded();
        let dirs = [
            self.user.clone(),
            self.tmp(),
            self.records(),
            self.saves(),
            downloaded.clone(),
            self.user.join("single"),
            self.user.join("multi"),
            self.user.join("mods"),
            self.user.join("packages"),
            downloaded.join("multi"),
            downloaded.join("packages"),
        ];
        for dir in dirs {
            if !dir.exists()
                && let Err(e) = std::fs::create_dir(&dir)
            {
                log.warning(format!("cannot make dir: {} ({e})", dir.display()));
            }
        }
    }

    /// The package folders and zip files, in loading order: the base
    /// package, the program's own data, each additional path, then the
    /// entries of each additional path's `packages` folder. A mod is taken
    /// from the last package that has it, so a player's mod replaces the
    /// program's mod of the same name.
    pub fn package_paths(&self, base: &str, additional: &[String]) -> Vec<PathBuf> {
        let base = self.root.join(base);
        let mut result = vec![base.clone()];
        result.extend(self.program_data.clone());
        result.extend(additional.iter().map(|p| self.package_dir(p)));
        for rp in additional {
            let pp = self.package_dir(rp).join("packages");
            let Ok(entries) = std::fs::read_dir(&pp) else {
                continue;
            };
            let mut names: Vec<OsString> = entries.flatten().map(|e| e.file_name()).collect();
            names.sort();
            for name in names {
                let p = pp.join(name);
                if p != base {
                    result.push(p);
                }
            }
        }
        result
    }

    /// Where an entry of `packages.additional` is: `user`, and a path
    /// under it, in the player's folder, wherever that folder is; any
    /// other entry under the game root.
    fn package_dir(&self, entry: &str) -> PathBuf {
        match Path::new(entry).strip_prefix("user") {
            Ok(rest) if rest.as_os_str().is_empty() => self.user.clone(),
            Ok(rest) => self.user.join(rest),
            Err(_) => self.root.join(entry),
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
mod tests {
    use super::*;
    use crate::package::PackageStack;

    /// Makes `dir` a game root: the rules and the importer's stamp.
    fn make_root(dir: &Path) {
        std::fs::create_dir_all(dir.join("res")).unwrap();
        std::fs::write(dir.join("res/rules.txt"), "").unwrap();
        let stamp = soundrts_import::stamp();
        std::fs::write(dir.join(soundrts_import::STAMP_FILE), stamp).unwrap();
    }

    #[test]
    fn the_explicit_root_wins_and_must_hold_the_data() {
        let dir = tempfile::tempdir().unwrap();
        make_root(dir.path());
        let other = tempfile::tempdir().unwrap();
        assert_eq!(
            find_root(
                Some(dir.path()),
                None,
                Some(other.path()),
                other.path(),
                None
            ),
            Ok(dir.path().to_path_buf())
        );
        assert_eq!(
            find_root(Some(other.path()), None, Some(dir.path()), dir.path(), None),
            Err(RootError {
                tried: vec![other.path().to_path_buf()]
            })
        );
        assert_eq!(
            find_root(None, Some(dir.path().into()), None, other.path(), None),
            Ok(dir.path().to_path_buf())
        );
    }

    #[test]
    fn a_relative_root_becomes_absolute_with_the_platforms_separators() {
        let dir = tempfile::tempdir().unwrap();
        make_root(&dir.path().join("a/b"));
        let root = find_root(Some(Path::new("a/b")), None, None, dir.path(), None).unwrap();
        assert_eq!(root, dir.path().join("a").join("b"));
        #[cfg(windows)]
        assert!(!root.to_string_lossy().contains('/'), "{}", root.display());
    }

    #[test]
    fn the_executable_folder_comes_before_the_current_folder() {
        let exe = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        for d in [exe.path(), cwd.path()] {
            make_root(d);
        }
        assert_eq!(
            find_root(None, None, Some(exe.path()), cwd.path(), None),
            Ok(exe.path().to_path_buf())
        );
        std::fs::remove_file(exe.path().join("res/rules.txt")).unwrap();
        assert_eq!(
            find_root(None, None, Some(exe.path()), cwd.path(), None),
            Ok(cwd.path().to_path_buf())
        );
    }

    #[test]
    fn the_originals_files_and_another_versions_data_are_no_root_and_the_error_says_so() {
        let original = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(original.path().join("res/ui")).unwrap();
        std::fs::write(original.path().join("res/rules.txt"), "").unwrap();
        std::fs::write(original.path().join("res/ui/tts.txt"), "5 hello").unwrap();
        let error = find_root(Some(original.path()), None, None, original.path(), None);
        let error = error.unwrap_err().to_string();
        assert!(
            error.contains("holds the files of the original game"),
            "{error}"
        );
        assert!(error.contains("soundrts --import"), "{error}");

        let other = tempfile::tempdir().unwrap();
        make_root(other.path());
        let stamp = other.path().join(soundrts_import::STAMP_FILE);
        std::fs::write(stamp, "soundrts-import 0 0").unwrap();
        let error = find_root(Some(other.path()), None, None, other.path(), None);
        let error = error.unwrap_err().to_string();
        assert!(
            error.contains("another version of the game imported"),
            "{error}"
        );
    }

    #[test]
    fn a_missing_root_error_says_how_to_get_the_data() {
        let empty = tempfile::tempdir().unwrap();
        let error = find_root(None, None, None, empty.path(), None).unwrap_err();
        assert!(error.to_string().contains("cargo fetch-upstream"));
        assert!(error.to_string().contains("soundrts --fetch-data"));
    }

    #[test]
    fn the_downloaded_data_is_found_last_and_never_replaces_an_explicit_root() {
        let exe = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        make_root(fetched.path());
        let found = |cli: Option<&Path>, env: Option<&Path>| {
            find_root(
                cli,
                env.map(Into::into),
                Some(exe.path()),
                cwd.path(),
                Some(fetched.path()),
            )
        };
        assert_eq!(found(None, None), Ok(fetched.path().to_path_buf()));
        let not_there = Err(RootError {
            tried: vec![empty.path().to_path_buf()],
        });
        assert_eq!(found(Some(empty.path()), None), not_there);
        assert_eq!(found(None, Some(empty.path())), not_there);
        make_root(cwd.path());
        assert_eq!(found(None, None), Ok(cwd.path().to_path_buf()));
        make_root(exe.path());
        assert_eq!(found(None, None), Ok(exe.path().to_path_buf()));

        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        assert_eq!(
            find_root(None, None, Some(a.path()), b.path(), Some(empty.path())),
            Err(RootError {
                tried: vec![
                    a.path().to_path_buf(),
                    b.path().to_path_buf(),
                    empty.path().to_path_buf()
                ]
            })
        );
    }

    #[test]
    fn the_downloaded_data_goes_in_the_players_folder() {
        assert_eq!(
            player_dir(Some("A".into()), Some("H".into())),
            Some(PathBuf::from("A").join("SoundRTS"))
        );
        assert_eq!(
            player_dir(None, Some("H".into())),
            Some(PathBuf::from("H").join(".SoundRTS"))
        );
        assert_eq!(player_dir(None, None), None);
        assert_eq!(
            crate::upstream::data_dir(Path::new("P")),
            PathBuf::from("P")
                .join("data")
                .join("f3bd98384fb991e17b55e2f40bf31bf9e1f14989")
        );
    }

    #[test]
    fn the_settings_folder_holds_packages_when_the_game_downloaded_its_data() {
        let settings = tempfile::tempdir().unwrap();
        let root = crate::upstream::data_dir(settings.path());
        std::fs::create_dir_all(root.join("res/multi")).unwrap();
        let paths = Paths {
            root,
            program_data: None,
            user: settings.path().to_path_buf(),
        };
        let user = &paths.user;
        std::fs::create_dir_all(user.join("mods/mine")).unwrap();
        std::fs::write(user.join("mods/mine/rules.txt"), "").unwrap();
        let packaged = user.join("packages/extra/mods/packaged");
        std::fs::create_dir_all(&packaged).unwrap();
        std::fs::write(packaged.join("rules.txt"), "").unwrap();
        std::fs::create_dir_all(user.join("single/journey")).unwrap();
        std::fs::create_dir_all(user.join("multi")).unwrap();
        std::fs::create_dir_all(paths.downloaded().join("multi")).unwrap();
        let map = std::fs::read(crate::testkit::game_root().join("res/multi/b1.txt")).unwrap();
        std::fs::write(user.join("multi/island.txt"), &map).unwrap();
        std::fs::write(paths.downloaded().join("multi/given.txt"), &map).unwrap();

        let params = std::sync::Arc::new(crate::parameters::Parameters::default());
        let log = Log::silent();
        let mut res = crate::client::open_resources(&paths, params, "", "", None, &log);
        assert_eq!(res.available_mods(), ["mine", "packaged"]);
        let campaigns: Vec<String> = res.campaigns().iter().map(|c| c.name.clone()).collect();
        assert_eq!(campaigns, ["journey"]);
        let maps = res.multiplayer_maps();
        let found: Vec<(&str, bool)> = maps
            .iter()
            .map(|m| (m.name.as_str(), m.downloaded))
            .collect();
        assert_eq!(found, [("given", true), ("island", false)]);
    }

    #[test]
    fn a_line_of_the_game_refused_at_the_start_is_reported_once_with_a_mod_and_a_soundpack() {
        let root = tempfile::tempdir().unwrap();
        for (file, text) in [
            ("res/ui/style.txt", "def unit\ntitle no_such_title\n"),
            ("user/mods/mine/ui/style.txt", "def unit\nshortcut m\n"),
            ("user/mods/pack/ui/style.txt", "def unit\nshortcut p\n"),
        ] {
            let path = root.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let paths = Paths {
            root: root.path().to_path_buf(),
            program_data: None,
            user: root.path().join("user"),
        };
        let params = std::sync::Arc::new(crate::parameters::Parameters::default());
        let log = Log::silent();
        log.keep_errors();
        let res =
            crate::client::open_resources(&paths, params, "mine,gone", "gone,pack", None, &log);
        assert_eq!(
            log.take_kept(),
            [
                "default/ui/style.txt, line 2: unit.title: no_such_title names no phrase and no sound"
            ]
        );
        assert_eq!((&*res.mods, &*res.soundpacks), ("mine", "pack"));
        let shortcut = res.style().get("unit").shortcut.clone();
        assert_eq!(shortcut, Some(vec!["p".to_owned()]));
    }

    #[test]
    fn a_user_folder_in_the_root_is_where_the_user_packages_were() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("user/packages/extra")).unwrap();
        let paths = Paths {
            root: root.path().to_path_buf(),
            program_data: None,
            user: find_user_dir(root.path(), Some("A".into()), None),
        };
        let additional: Vec<String> = ["", "user", "user/downloaded", "more"]
            .map(String::from)
            .to_vec();
        assert_eq!(
            paths.package_paths("res", &additional),
            [
                root.path().join("res"),
                root.path().to_path_buf(),
                root.path().join("user"),
                root.path().join("user").join("downloaded"),
                root.path().join("more"),
                root.path().join("user").join("packages").join("extra"),
            ]
        );
    }

    #[test]
    fn the_user_folder_follows_upstream_precedence() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            find_user_dir(root.path(), Some("A".into()), Some("H".into())),
            PathBuf::from("A").join("SoundRTS")
        );
        assert_eq!(
            find_user_dir(root.path(), None, Some("H".into())),
            PathBuf::from("H").join(".SoundRTS")
        );
        std::fs::create_dir(root.path().join("user")).unwrap();
        assert_eq!(
            find_user_dir(root.path(), Some("A".into()), None),
            root.path().join("user")
        );
    }

    #[test]
    fn the_data_next_to_the_program_comes_before_the_checkouts() {
        let exe = tempfile::tempdir().unwrap();
        let checkout = tempfile::tempdir().unwrap();
        let checkout = checkout.path().join("data");
        let found = || find_program_data(Some(exe.path()), Some(&checkout));
        assert_eq!(found(), None);
        std::fs::create_dir(&checkout).unwrap();
        assert_eq!(found(), Some(checkout.clone()));
        std::fs::create_dir(exe.path().join("data")).unwrap();
        assert_eq!(found(), Some(exe.path().join("data")));
        assert_eq!(find_program_data(None, None), None);
    }

    /// Writes a mod whose rules are `rules`.
    fn make_mod(package: &Path, name: &str, rules: &str) {
        let dir = package.join("mods").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("rules.txt"), rules).unwrap();
    }

    #[test]
    fn a_mod_of_the_program_is_found_and_a_players_mod_of_the_same_name_replaces_it() {
        let root = tempfile::tempdir().unwrap();
        let program_data = tempfile::tempdir().unwrap();
        make_root(root.path());
        make_mod(program_data.path(), "crazy", "program");
        let paths = Paths {
            root: root.path().to_path_buf(),
            program_data: Some(program_data.path().to_path_buf()),
            user: root.path().join("user"),
        };
        let additional = ["".to_owned(), "user".to_owned()];
        let package_paths = paths.package_paths("res", &additional);
        assert_eq!(
            package_paths,
            [
                root.path().join("res"),
                program_data.path().to_path_buf(),
                root.path().join(""),
                root.path().join("user"),
            ]
        );
        let rules = |stack: &PackageStack| {
            let found = stack.find_mod("crazy").unwrap();
            found.read_text("rules.txt").unwrap()
        };
        let stack = PackageStack::new(&package_paths);
        let names: Vec<String> = stack.mods().into_iter().map(|m| m.name).collect();
        assert_eq!(names, ["crazy"]);
        assert_eq!(rules(&stack), "program");

        make_mod(&root.path().join("user"), "crazy", "player");
        let stack = PackageStack::new(&paths.package_paths("res", &additional));
        assert_eq!(stack.mods().len(), 1);
        assert_eq!(rules(&stack), "player");
    }
}
