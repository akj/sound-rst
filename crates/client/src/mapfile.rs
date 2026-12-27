//! Map files: a text file, or a package with `map.txt` and its own
//! resources. The client reads the header; the simulation reads the text.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::string_slice,
    clippy::arithmetic_side_effects
)]

use std::path::Path;
use std::sync::{Arc, OnceLock};

use soundrts_protocol::{MAX_TITLE_PARTS, MapData, MapFileName, MapHash, MapInfo};
use soundrts_world::MapHeader;
use soundrts_world::msg::{Msg, MsgPart};

use crate::layers::Layer;
use crate::package::{MAX_PACKAGE_BYTES, Package, decode_text, read_file};

/// A map, as the menus and the resource stack see it.
#[derive(Clone, Debug)]
pub struct Map {
    /// The file name without extension, restricted to `A-Za-z0-9._-`.
    pub name: String,
    /// The text of the map, with `\n` line ends.
    pub definition: String,
    /// The map's own resources, for a map package.
    pub resources: Option<Package>,
    /// The name, then what the `title` line names. The player hears it
    /// through [`crate::resource::Resources::map_title`].
    pub title: Msg,
    pub nb_players_min: i64,
    pub nb_players_max: i64,
    /// Official maps come from the base package.
    pub official: bool,
    /// The map came from a server, now or in an earlier game: its
    /// resources may add to the interface but not change it (see
    /// [`crate::resource::Resources::set_map`]).
    pub downloaded: bool,
    /// The mod that brings it, if one does.
    pub of_mod: Option<String>,
    /// The name with its extension (`.txt` or `.zip`) for a map file; just
    /// the name for a folder.
    pub file_name: String,
    /// The bytes of the map file; `None` for a folder, which cannot be sent
    /// to other players.
    pub bytes: Option<Arc<Vec<u8>>>,
    /// The hash of `bytes`, once it was asked for.
    hash: OnceLock<MapHash>,
}

/// The title of a map from what a host said of it: its name, said as
/// written, then what its `title` line names.
pub fn title_of(info: &MapInfo) -> Msg {
    [vec![name_of(info)], info.title.clone()].concat()
}

/// The name of a map from what a host said of it, said as written.
pub fn name_of(info: &MapInfo) -> MsgPart {
    MsgPart::literal(name_from_path(info.file_name.as_str()))
}

/// The map name from a file name.
pub fn name_from_path(path: &str) -> String {
    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let stem = match base.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => base,
    };
    stem.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect()
}

impl Map {
    /// Reads a map from a file or folder on disk.
    pub fn from_path(path: &Path) -> std::io::Result<Map> {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if path.is_dir() {
            let mut m = Self::from_package(Package::from_path(path)?, name_from_path(&name))?;
            m.file_name = name;
            Ok(m)
        } else {
            Self::from_bytes(read_file(path, MAX_PACKAGE_BYTES)?, &name)
        }
    }

    /// Reads a map that came from a server, as [`Map::from_bytes`].
    pub fn from_server(buffer: Vec<u8>, name_with_ext: &str) -> std::io::Result<Map> {
        let mut map = Self::from_bytes(buffer, name_with_ext)?;
        map.downloaded = true;
        Ok(map)
    }

    /// Reads a map from its bytes and its file name: text if the name ends
    /// with `.txt`, else a zipped package.
    pub fn from_bytes(buffer: Vec<u8>, name_with_ext: &str) -> std::io::Result<Map> {
        let name = name_from_path(name_with_ext);
        let bytes = Arc::new(buffer.clone());
        let mut map = if name_with_ext.ends_with(".txt") {
            let definition = decode_text(&buffer);
            Self::from_definition(definition, name, None)
        } else {
            let package = Package::from_zip_bytes(name_with_ext.to_owned(), buffer)?;
            Self::from_package(package, name)?
        };
        let base = name_with_ext
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(name_with_ext);
        map.file_name = base.to_owned();
        map.bytes = Some(bytes);
        Ok(map)
    }

    /// The SHA-256 of the map file; `None` for a folder.
    pub fn hash(&self) -> Option<MapHash> {
        let bytes = self.bytes.as_deref()?;
        Some(self.hash.get_or_init(|| MapHash::of(bytes)).clone())
    }

    /// The file name other players get: the name and the extension.
    fn wire_file_name(&self) -> Option<MapFileName> {
        let ext = if self.file_name.ends_with(".txt") {
            ".txt"
        } else {
            ".zip"
        };
        MapFileName::new(format!("{}{ext}", self.name)).ok()
    }

    /// What the `title` line names: not the map's name, and not the sound
    /// that marks a map that is not official.
    pub fn named_title(&self) -> Msg {
        let named = |p: &&MsgPart| matches!(p, MsgPart::Name(_) | MsgPart::Count(_));
        self.title.iter().filter(named).cloned().collect()
    }

    /// The layer of the map's own resources, if it has any.
    pub fn layer(&self) -> Option<Layer> {
        let package = self.resources.clone()?;
        Some(if self.downloaded {
            Layer::MapFromServer(package)
        } else {
            Layer::Map(package)
        })
    }

    /// What a host tells the server and the other players about this map;
    /// `None` for a map that cannot be sent (a folder, or a name too long).
    pub fn info(&self) -> Option<MapInfo> {
        Some(MapInfo {
            file_name: self.wire_file_name()?,
            hash: self.hash()?,
            title: self.named_title(),
            nb_players_min: u8::try_from(self.nb_players_min).ok()?,
            nb_players_max: u8::try_from(self.nb_players_max).ok()?,
        })
    }

    /// The map file, to send to the server or a player.
    pub fn data(&self) -> Option<MapData> {
        let bytes = soundrts_protocol::MapBytes::new(self.bytes.as_deref()?.clone()).ok()?;
        Some(MapData {
            file_name: self.wire_file_name()?,
            bytes,
        })
    }

    fn from_package(package: Package, name: String) -> std::io::Result<Map> {
        let resources = package.with_name(&name);
        let definition = resources.read_text("map.txt").ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "it holds no map.txt")
        })?;
        Ok(Self::from_definition(definition, name, Some(resources)))
    }

    fn from_definition(definition: String, name: String, resources: Option<Package>) -> Map {
        let (header, _) = MapHeader::read(&definition);
        let mut title: Msg = vec![MsgPart::literal(name.as_str())];
        title.extend(header.title.into_iter().take(MAX_TITLE_PARTS));
        Map {
            nb_players_min: header.nb_players_min,
            nb_players_max: header.nb_players_max,
            name,
            definition,
            resources,
            title,
            official: false,
            downloaded: false,
            file_name: String::new(),
            bytes: None,
            of_mod: None,
            hash: OnceLock::new(),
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
    use crate::testkit::imported_tests_dir;

    #[test]
    fn a_text_map_has_its_name_title_and_player_counts() {
        let m = Map::from_path(&imported_tests_dir().join("jl1.txt")).unwrap();
        assert_eq!(m.name, "jl1");
        assert_eq!(
            m.title,
            vec![MsgPart::literal("jl1"), MsgPart::Name("numeral_1".into())]
        );
        assert_eq!((m.nb_players_min, m.nb_players_max), (2, 2));
    }

    #[test]
    fn a_name_keeps_only_safe_characters() {
        assert_eq!(name_from_path("multi/My map (2).txt"), "Mymap2");
        assert_eq!(name_from_path("jl4.zip"), "jl4");
    }

    #[test]
    fn a_title_keeps_at_most_the_parts_a_title_may_have() {
        let line = "numeral_1 ".repeat(MAX_TITLE_PARTS + 1);
        let m = Map::from_bytes(format!("title {line}\n").into_bytes(), "t.txt").unwrap();
        assert_eq!(m.title.len(), 1 + MAX_TITLE_PARTS);
    }

    #[test]
    fn a_title_names_phrases_and_sounds_and_the_host_tells_the_other_players() {
        let text = "title chapter 2 voice/own/attack\nnb_players_min 2\nnb_players_max 2\n";
        let m = Map::from_bytes(text.as_bytes().to_vec(), "t.txt").unwrap();
        let named = [
            MsgPart::Name("chapter".into()),
            MsgPart::Count(2),
            MsgPart::Name("voice/own/attack".into()),
        ];
        assert_eq!(
            m.title,
            [vec![MsgPart::literal("t")], named.to_vec()].concat()
        );
        let info = m.info().unwrap();
        assert_eq!(info.title, named);
        assert!(info.title_is_valid());
        assert_eq!(title_of(&info), m.title);
        // The lines are read as a game reads them: with comments, blanks and
        // backslashes, and the last one counts.
        let text = "title chapter 1\n\ttitle chapter \\\n 2 ; the second\n\
                    nb_players_min 2 ; a duel\nnb_players_max +3\n";
        let m = Map::from_bytes(text.as_bytes().to_vec(), "t.txt").unwrap();
        assert_eq!(
            m.named_title(),
            [MsgPart::Name("chapter".into()), MsgPart::Count(2)]
        );
        assert_eq!((m.nb_players_min, m.nb_players_max), (2, 3));
        // A line with a word that is no name and no count is no title.
        let m = Map::from_bytes(b"title Chapter 2\n".to_vec(), "t.txt").unwrap();
        assert_eq!(m.title, [MsgPart::literal("t")]);
    }
}
