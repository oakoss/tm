//! Which Release a commit shipped in, from the bump files it adds and the
//! repo's tags. Read from git when asked and stored nowhere.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use serde_json::{Value, json};

use crate::error::CliError;
use crate::output::printable;
use crate::scan;
use crate::tags::{Left, Tags, Whose};

/// The size of version change a bump file asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Level {
    Patch,
    Minor,
    Major,
}

const LEVELS: [(&str, Level); 3] = [
    ("patch", Level::Patch),
    ("minor", Level::Minor),
    ("major", Level::Major),
];

impl Level {
    fn read(text: &str) -> Option<Self> {
        let found = LEVELS.iter().find(|(name, _)| *name == text);
        found.map(|(_, level)| *level)
    }

    pub(crate) fn name(self) -> &'static str {
        LEVELS[self as usize].0
    }
}

/// What a commit's bump files release.
#[derive(Debug, Default)]
pub(crate) struct Ships {
    /// How many bump files the commit adds.
    files: usize,
    /// How many of them could not be read.
    pub(crate) unread: usize,
    pub(crate) components: Vec<Component>,
    /// The bump files that name no Component, or cannot be read.
    rest: Vec<String>,
    /// What of them could not be read.
    pub(crate) gaps: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct Component {
    pub(crate) name: String,
    pub(crate) level: Level,
    pub(crate) state: State,
}

/// What is known of a Component, the more telling the greater.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum State {
    /// No Release shipped it, and its bump file is gone from the default branch
    /// or names the Component no more.
    Gone,
    /// Git cannot read a tag or a bump file that would tell.
    Unknown,
    /// Its bump file on the default branch still names it.
    Waiting,
    /// The tag of the first Release that shipped it.
    Released(String),
}

impl State {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Gone => "gone",
            Self::Unknown => "unknown",
            Self::Waiting => "waiting",
            Self::Released(_) => "released",
        }
    }
}

/// The tags and waiting bump files of a repo that uses bump files.
pub(crate) struct Releases<'a> {
    dir: &'a Path,
    tags: Tags,
    /// Whether git could not read some tag.
    unread_tags: bool,
    /// The blob of each bump file on the default branch, by name.
    waiting: HashMap<String, String>,
    /// What could not be read.
    pub(crate) gaps: Vec<String>,
}

impl<'a> Releases<'a> {
    /// `None` where the branch `default`, a full ref, has no `.changeset`.
    pub(crate) fn read(dir: &'a Path, default: &str) -> Result<Option<Self>, CliError> {
        let tree = ["ls-tree", "--full-tree", "-z", default, ".changeset/"];
        let listed = scan::git_from(dir, &tree, "")?;
        let listed = String::from_utf8_lossy(&listed);
        if listed.is_empty() {
            return Ok(None);
        }
        let waiting = listed.split('\0').filter_map(|entry| {
            let (about, path) = entry.split_once('\t')?;
            Some((
                bump_file(path)?.to_owned(),
                about.rsplit(' ').next()?.to_owned(),
            ))
        });
        let mut releases = Self {
            dir,
            tags: Tags::default(),
            unread_tags: false,
            waiting: waiting.collect(),
            gaps: Vec::new(),
        };
        releases.read_tags()?;
        Ok(Some(releases))
    }

    fn read_tags(&mut self) -> Result<(), CliError> {
        let (names, unread) = scan::refs(self.dir, "--format=%(refname)", &["refs/tags"])?;
        for said in unread {
            self.tag_gap(&format!("git said: {said}"));
        }
        let names: Vec<&str> = names.lines().collect();
        // git lists a tag whose object is missing without a word; only asking
        // what it leads to shows that.
        let asked: Vec<String> = names.iter().map(|name| format!("{name}^{{}}")).collect();
        let asked: Vec<&str> = asked.iter().map(String::as_str).collect();
        let printed = scan::git_from(self.dir, &["cat-file", "--batch-check"], &lines(&asked))?;
        let printed = String::from_utf8_lossy(&printed);
        let mut tags = Vec::new();
        for (name, led_to) in names.into_iter().zip(printed.lines()) {
            let name = name.strip_prefix("refs/tags/").unwrap_or(name);
            let words: Vec<&str> = led_to.split(' ').collect();
            match words[..] {
                [commit, "commit", _] => tags.push((name, commit)),
                // A tag of a file or a folder.
                [_, "blob" | "tree", _] => {}
                _ => self.tag_gap(&format!("git cannot read the tag {}", printable(name))),
            }
        }
        if tags.is_empty() {
            return Ok(());
        }
        let commits: Vec<&str> = tags.iter().map(|(_, commit)| *commit).collect();
        let walk = ["rev-list", "--topo-order", "--parents", "--stdin"];
        let history = scan::git_from(self.dir, &walk, &lines(&commits))?;
        let left = self.left(&tags)?;
        self.tags = Tags::of(&tags, &String::from_utf8_lossy(&history), &left);
        Ok(())
    }

    /// What the commit of each of `tags` has yet to release.
    fn left<'t>(&mut self, tags: &[(&str, &'t str)]) -> Result<HashMap<&'t str, Left>, CliError> {
        // By way of the folder above, since git answers alike for a folder
        // that is not there and one it cannot read.
        let roots: Vec<String> = tags
            .iter()
            .map(|(_, at)| format!("{at}^{{tree}}"))
            .collect();
        let roots: Vec<&str> = roots.iter().map(String::as_str).collect();
        let roots = objects(self.dir, &roots)?;
        let mut folders = Vec::new();
        for ((name, commit), root) in tags.iter().zip(roots) {
            let Some(root) = root else {
                self.left_gap(name);
                continue;
            };
            let mut entries = tree_entries(&root, commit.len() / 2).into_iter();
            let folder = entries.find(|(entry, _)| entry == "40000 .changeset");
            folders.extend(folder.map(|(_, id)| (*name, *commit, id)));
        }
        let ids: Vec<&str> = folders.iter().map(|(.., id)| id.as_str()).collect();
        let mut files = Vec::new();
        for ((name, commit, _), folder) in folders.iter().zip(objects(self.dir, &ids)?) {
            let Some(folder) = folder else {
                self.left_gap(name);
                continue;
            };
            for (entry, id) in tree_entries(&folder, commit.len() / 2) {
                let file = entry.split_once(' ').map(|(_, file)| file.to_owned());
                let file = file.filter(|file| is_bump_file(file));
                files.extend(file.map(|file| (*name, *commit, file, id)));
            }
        }
        let blobs: Vec<&str> = files.iter().map(|(.., id)| id.as_str()).collect();
        let texts = blob_texts(self.dir, &blobs)?;
        let mut left: HashMap<&str, Left> = HashMap::new();
        for (name, commit, file, id) in files {
            // One git has that is no bump file is left, and told of its commit.
            if !texts.contains_key(&id) {
                let (file, tag) = (printable(&file), printable(name));
                self.gap(format!(
                    "a change may be shown as released too late, since git cannot read bump \
                     file {file} as the tag {tag} has it"
                ));
            }
            let named = texts.get(&id).and_then(|text| bumps(text));
            let named = named.map(|bumps| bumps.into_iter().map(|(name, _)| name).collect());
            left.entry(commit).or_default().insert(file, named);
        }
        Ok(left)
    }

    fn left_gap(&mut self, tag: &str) {
        let tag = printable(tag);
        self.gap(format!(
            "a change may be shown as released too early, since git cannot read what the tag \
             {tag} had yet to release"
        ));
    }

    fn tag_gap(&mut self, why: &str) {
        self.unread_tags = true;
        self.gap(format!("a Release may be missing, since {why}"));
    }

    /// Keeps `gap`, once.
    pub(crate) fn gap(&mut self, gap: String) {
        if !self.gaps.contains(&gap) {
            self.gaps.push(gap);
        }
    }

    /// Refuses a `typed` name that is no Release here, with the nearest.
    pub(crate) fn check(&self, typed: &str) -> Result<(), CliError> {
        if self.tags.whose(typed).is_some() {
            return Ok(());
        }
        let near = self.tags.nearest(typed);
        let known = if near.is_empty() {
            "no tag here is, and one would be named v1.2.3 or name@1.2.3".to_owned()
        } else {
            format!("the nearest here: {}", near.join(", "))
        };
        let (typed, known) = (printable(typed), printable(&known));
        let message =
            format!("no tag {typed} is a Release here; {known}; git fetch --tags may bring more");
        Err(CliError::new("not_found", message).with("nearest", near))
    }

    /// Whether `commit`, which `ships` was read of, belongs with `release`, or
    /// for none, with what is not released.
    pub(crate) fn has(&mut self, release: Option<&str>, commit: &str, ships: &Ships) -> bool {
        let components = ships.components.iter();
        if (components.map(|one| &one.state)).any(|state| self.lists(release, state)) {
            return true;
        }
        if !ships.components.is_empty() && ships.rest.is_empty() {
            return false;
        }
        let rest: Vec<&str> = ships.rest.iter().map(String::as_str).collect();
        let Some(release) = release else {
            return self.tags.opener(&Whose::Anyones, commit, &rest).is_none();
        };
        let Some(whose) = self.tags.whose(release) else {
            return false;
        };
        let first = self.tags.opener(&whose, commit, &rest).map(str::to_owned);
        first.is_some_and(|first| self.tags.covers(release, &first))
    }

    /// Whether `release` covers a Component in `state`, or for none, whether
    /// it is not released.
    pub(crate) fn lists(&self, release: Option<&str>, state: &State) -> bool {
        match (release, state) {
            (Some(release), State::Released(tag)) => self.tags.covers(release, tag),
            (Some(_), _) | (None, State::Released(_)) => false,
            (None, _) => true,
        }
    }

    /// What each of `commits`, by full id, releases, in their order. They are
    /// on the default branch, and the clone is not shallow: git shows the
    /// first commit of a shallow one as adding every file.
    pub(crate) fn of(&mut self, commits: &[&str]) -> Result<Vec<Ships>, CliError> {
        let tree = [
            "diff-tree",
            "--stdin",
            "-r",
            "-z",
            "--root",
            "--diff-merges=first-parent",
            "--diff-filter=A",
            "--",
            ":(top).changeset/",
        ];
        let printed = scan::git_from(self.dir, &tree, &lines(commits))?;
        let printed = String::from_utf8_lossy(&printed);
        let added = added(&printed);
        let files = added.values().flatten();
        let blobs: Vec<&str> = files
            .flat_map(|(name, blob)| {
                let now = self.waiting.get(*name).map(String::as_str);
                [Some(*blob), now].into_iter().flatten()
            })
            .collect();
        let texts = blob_texts(self.dir, &blobs)?;
        let ships = commits.iter().map(|id| {
            let files = added.get(id).map_or(&[][..], Vec::as_slice);
            self.ships(id, files, &texts)
        });
        Ok(ships.collect())
    }

    /// What the commit `id` releases, by the name and blob of each bump file
    /// it adds.
    fn ships(
        &mut self,
        id: &str,
        files: &[(&str, &str)],
        texts: &HashMap<String, String>,
    ) -> Ships {
        let read = |blob: &str| texts.get(blob).and_then(|text| bumps(text));
        let mut ships = Ships {
            files: files.len(),
            ..Ships::default()
        };
        let mut named: BTreeMap<String, (Level, State, Vec<&str>)> = BTreeMap::new();
        for (name, blob) in files {
            let Some(bumps) = read(blob) else {
                ships.unread += 1;
                ships.rest.push((*name).to_owned());
                let name = printable(name);
                let gap = format!("{}: cannot read its bump file {name}", &id[..7]);
                ships.gaps.push(gap);
                continue;
            };
            let now = self.waiting.get(*name).map(|blob| read(blob));
            if let Some(None) = now {
                let name = printable(name);
                let gap = format!("cannot read bump file {name} as it is now");
                ships.gaps.push(gap);
            }
            if bumps.is_empty() {
                ships.rest.push((*name).to_owned());
            }
            for (component, level) in bumps {
                let state = match &now {
                    Some(None) => State::Unknown,
                    Some(Some(now)) if now.iter().any(|(name, _)| *name == component) => {
                        State::Waiting
                    }
                    _ => State::Gone,
                };
                match named.entry(component) {
                    Entry::Vacant(new) => {
                        new.insert((level, state, vec![*name]));
                    }
                    Entry::Occupied(mut held) => {
                        let held = held.get_mut();
                        held.0 = held.0.max(level);
                        held.2.push(*name);
                        if state > held.1 {
                            held.1 = state;
                        }
                    }
                }
            }
        }
        let components = named.into_iter().map(|(name, (level, state, files))| {
            let state = match self.tags.first(&Whose::Component(name.clone()), id, &files) {
                Some(tag) => State::Released(tag.to_owned()),
                None if self.unread_tags => State::Unknown,
                None => state,
            };
            Component { name, level, state }
        });
        ships.components = components.collect();
        ships
    }
}

impl Ships {
    pub(crate) fn json(&self) -> Value {
        let components = self.components.iter().map(|component| {
            let release = match &component.state {
                State::Released(tag) => Some(tag),
                _ => None,
            };
            json!({
                "component": component.name,
                "level": component.level.name(),
                "state": component.state.name(),
                "release": release,
            })
        });
        json!({
            "bump_files": self.files,
            "unread": self.unread,
            "components": components.collect::<Vec<_>>(),
        })
    }

    pub(crate) fn said(&self) -> String {
        if self.components.is_empty() && self.unread == 0 {
            return match self.files {
                0 => "no bump file in this commit".to_owned(),
                _ => "its bump file releases nothing".to_owned(),
            };
        }
        let (mut tags, mut waiting) = (Vec::new(), Vec::new());
        let (mut gone, mut unknown) = (Vec::new(), Vec::new());
        for Component { name, level, state } in &self.components {
            let sized = format!("{name} ({})", level.name());
            match state {
                State::Released(tag) => tags.push(tag.clone()),
                State::Waiting => waiting.push(sized),
                State::Gone => gone.push(sized),
                State::Unknown => unknown.push(sized),
            }
        }
        let parts = [
            ("ships in ", tags, ""),
            ("not released yet: ", waiting, ""),
            (
                "no Release here shipped it, and its bump file is gone or names it no more: ",
                gone,
                "; git fetch --tags may bring one",
            ),
            (
                "unknown, since git cannot read a tag or a bump file: ",
                unknown,
                "",
            ),
        ];
        let parts = parts
            .into_iter()
            .filter(|(_, listed, _)| !listed.is_empty());
        let mut parts: Vec<String> = parts
            .map(|(before, listed, after)| format!("{before}{}{after}", listed.join(", ")))
            .collect();
        if self.unread > 0 {
            parts.push(format!(
                "bump files that cannot be read: {} of {}",
                self.unread, self.files
            ));
        }
        printable(&parts.join("; "))
    }
}

/// The name of the bump file at `path`, or `None` for another file.
fn bump_file(path: &str) -> Option<&str> {
    let name = path.strip_prefix(".changeset/")?;
    is_bump_file(name).then_some(name)
}

fn is_bump_file(name: &str) -> bool {
    let other = name == "README.md" || name.starts_with('_') || name.contains('/');
    !other && name.strip_suffix(".md").is_some()
}

/// The name and blob of each bump file each commit adds, from what
/// `git diff-tree --stdin -r -z` printed. It prints nothing for a commit that
/// adds no file.
fn added(printed: &str) -> HashMap<&str, Vec<(&str, &str)>> {
    let mut added: HashMap<&str, Vec<(&str, &str)>> = HashMap::new();
    let mut commit = "";
    let mut fields = printed.split_terminator('\0');
    while let Some(field) = fields.next() {
        // `:<mode> <mode> <blob> <blob> A`, then the path, or a commit's id.
        let Some(about) = field.strip_prefix(':') else {
            commit = field;
            continue;
        };
        let name = fields.next().and_then(bump_file);
        if let (Some(blob), Some(name)) = (about.split(' ').nth(3), name) {
            added.entry(commit).or_default().push((name, blob));
        }
    }
    added
}

fn lines(ids: &[&str]) -> String {
    ids.iter().flat_map(|id| [*id, "\n"]).collect()
}

/// The text of each of `blobs`, by id, but for those git does not have.
fn blob_texts(dir: &Path, blobs: &[&str]) -> Result<HashMap<String, String>, CliError> {
    let texts = blobs.iter().zip(objects(dir, blobs)?);
    let texts = texts.filter_map(|(blob, text)| {
        let text = String::from_utf8_lossy(&text?).into_owned();
        Some(((*blob).to_owned(), text))
    });
    Ok(texts.collect())
}

/// What git holds under each of `names`, in their order, but for those it
/// does not have.
fn objects(dir: &Path, names: &[&str]) -> Result<Vec<Option<Vec<u8>>>, CliError> {
    let printed = scan::git_from(dir, &["cat-file", "--batch"], &lines(names))?;
    let mut rest = printed.as_slice();
    let mut next = || {
        // `<id> <type> <size>`, the content and a line break, or
        // `<name> missing`.
        let end = rest.iter().position(|byte| *byte == b'\n')?;
        let about = String::from_utf8_lossy(&rest[..end]);
        rest = &rest[end + 1..];
        let size = about.split(' ').nth(2)?.parse().ok()?;
        let (content, after) = rest.split_at_checked(size)?;
        rest = after.get(1..).unwrap_or_default();
        Some(content.to_vec())
    };
    Ok(names.iter().map(|_| next()).collect())
}

/// The entries of a folder as git stores it, each a mode and name with the id
/// it leads to: `<mode> <name>`, a NUL and an id of `id` bytes.
fn tree_entries(mut tree: &[u8], id: usize) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    while let Some(end) = tree.iter().position(|byte| *byte == 0) {
        let Some((entry, rest)) = tree.split_at_checked(end + 1 + id) else {
            break;
        };
        let name = String::from_utf8_lossy(&entry[..end]).into_owned();
        let mut id = String::new();
        for byte in &entry[end + 1..] {
            let _ = write!(id, "{byte:02x}");
        }
        entries.push((name, id));
        tree = rest;
    }
    entries
}

/// The Components a bump file's frontmatter releases and how far each bumps, or
/// `None` for one that is no bump file.
fn bumps(text: &str) -> Option<Vec<(String, Level)>> {
    let mut lines = text.lines().map(str::trim);
    lines.next().filter(|line| *line == "---")?;
    let mut bumps = Vec::new();
    for line in lines {
        if line == "---" {
            return Some(bumps);
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, level) = line.rsplit_once(':')?;
        let name = name.trim();
        let quoted = ['"', '\''].iter().find_map(|quote| {
            let rest = name.strip_prefix(*quote)?;
            rest.strip_suffix(*quote)
        });
        let name = quoted.unwrap_or(name);
        // What bytes that are not UTF-8 were read as.
        if name.contains(char::REPLACEMENT_CHARACTER) {
            return None;
        }
        if level.trim() != "none" {
            bumps.push((name.to_owned(), Level::read(level.trim())?));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bump_file_is_read_by_its_frontmatter() {
        let text = "---\n# why\n\"@x/ui\": minor\n'b': none\nc : patch\n\n---\n\nd: major\n";
        let read = [("@x/ui", Level::Minor), ("c", Level::Patch)];
        let read = read.map(|(name, level)| (name.to_owned(), level));
        assert_eq!(bumps(text), Some(read.to_vec()));
        assert_eq!(bumps("---\r\n---\r\nnone\r\n"), Some(Vec::new()));
        for other in [
            "",
            "a: minor\n---\n",
            "---\na: minor\n",
            "---\na: big\n---\n",
            "---\na\n---\n",
            "---\na\u{fffd}: minor\n---\n",
        ] {
            assert_eq!(bumps(other), None, "{other:?}");
        }
        for (name, level) in LEVELS {
            assert_eq!(level.name(), name);
        }
    }
}
