//! Curated retail Sega Dreamcast release catalog (`games.tsv`), using the same
//! seven-column tab-separated format as `forge-sweep`.
//!
//! Each non-comment line has seven tab-separated fields:
//! 1. 40-char lowercase SHA-1 of the 256-byte IP.BIN header (`dcemu-lab identify`)
//! 2. Canonical lowercase title slug (`id`, 1..=64 chars)
//! 3. Lowercase release token ending with the first 8 hex chars of field 1
//! 4. Display title name
//! 5. Optional publisher
//! 6. Optional `|`-separated aliases
//! 7. `""` or `"no-pictures"` for retail games for adults

use std::collections::BTreeMap;
#[cfg(test)]
use std::collections::BTreeSet;

use forge_lab::data::Title;

/// Embedded retail Sega Dreamcast catalog.
pub(crate) const GAMES: &str = include_str!("../games.tsv");

/// One retail Sega Dreamcast release from `games.tsv`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Game {
    /// Canonical title id.
    pub id: &'static str,
    /// Release token unique within `id`.
    pub release: &'static str,
    /// Display title name.
    pub name: &'static str,
    /// Optional publisher name.
    pub publisher: &'static str,
    /// Optional `|`-separated aliases.
    pub aliases: &'static str,
    /// Whether screenshots of this title may be published.
    pub pictures: bool,
}

impl Game {
    /// Converts this catalog entry into a `forge_lab::data::Title`.
    #[must_use]
    pub(crate) fn title(&self) -> Title {
        Title {
            id: self.id.into(),
            name: self.name.into(),
            aliases: self.aliases.split('|').filter(|a| !a.is_empty()).map(Into::into).collect(),
            publisher: self.publisher.into(),
            pictures: self.pictures,
            known: Vec::new(),
        }
    }
}

fn data_lines(list: &'static str) -> impl Iterator<Item = &'static str> {
    list.lines().filter(|line| !line.starts_with('#') && !line.is_empty())
}

fn parse_line(line: &'static str) -> Option<(&'static str, Game)> {
    let fields: Vec<_> = line.split('\t').collect();
    let [key, id, release, name, publisher, aliases, pictures] = fields[..] else {
        return None;
    };
    let pictures = match pictures {
        "" => true,
        "no-pictures" => false,
        _ => return None,
    };
    Some((key, Game { id, release, name, publisher, aliases, pictures }))
}

/// Parses every valid release in `list`, keyed by its 40-char lowercase SHA-1.
#[must_use]
pub(crate) fn all(list: &'static str) -> BTreeMap<&'static str, Game> {
    data_lines(list).filter_map(parse_line).collect()
}

/// Validates every line of `list` against `forge-sweep` and `forge-lab` rules.
#[cfg(test)]
pub(crate) fn check(list: &'static str) -> Result<(), String> {
    let games = all(list);
    if games.len() != data_lines(list).count() {
        return Err("a line does not have seven fields, or a key appears twice".into());
    }
    let word = |s: &str| {
        (1..=64).contains(&s.len())
            && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    let mut folders = BTreeSet::new();
    let mut titles = BTreeMap::new();
    for (key, game) in games {
        let is_key = key.len() == 40
            && key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !(is_key && word(game.id) && word(game.release) && game.release.ends_with(&key[..8])) {
            return Err(format!("{key}: a field is not as it should be"));
        }
        let folder = format!("{}-{}", game.id, game.release);
        if folder.len() >= 90 || !folders.insert(folder) {
            return Err(format!("{key}: id and release are too long, or duplicated"));
        }
        let title = game.title();
        title.validate().map_err(|why| format!("{key}: {why} ({:?})", title.name))?;
        if *titles.entry(game.id).or_insert_with(|| title.clone()) != title {
            return Err(format!("{key}: {} metadata differs across lines", game.id));
        }
    }
    Ok(())
}
