//! Which Release a commit shipped in, from the bump files it adds and the
//! repo's tags. Read from git when asked and stored nowhere.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde_json::{Value, json};

use crate::error::CliError;
use crate::output::printable;
use crate::scan;

/// The size of version change a bump file asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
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

    fn name(self) -> &'static str {
        LEVELS[self as usize].0
    }
}

/// What a commit's bump files release.
#[derive(Debug, Default)]
pub(crate) struct Ships {
    /// How many bump files the commit adds.
    files: usize,
    /// How many of them could not be read.
    unread: usize,
    components: Vec<Component>,
}

#[derive(Debug)]
struct Component {
    name: String,
    level: Level,
    state: State,
}

/// What is known of a Component, the more telling the greater.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum State {
    /// No tag holds the commit, and its bump file is gone from the default
    /// branch or names the Component no more.
    Gone,
    /// Git cannot read a tag or a bump file that would tell.
    Unknown,
    /// Its bump file on the default branch still names it.
    Waiting,
    /// The tag of the first Release that holds the commit.
    Released(String),
}

impl State {
    fn name(&self) -> &'static str {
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
        let walk = ["rev-list", "--parents", "--stdin"];
        let history = scan::git_from(self.dir, &walk, &lines(&commits))?;
        self.tags = Tags::of(&tags, &String::from_utf8_lossy(&history));
        Ok(())
    }

    fn tag_gap(&mut self, why: &str) {
        self.unread_tags = true;
        self.gap(format!("a Release may be missing, since {why}"));
    }

    fn gap(&mut self, gap: String) {
        if !self.gaps.contains(&gap) {
            self.gaps.push(gap);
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
        let mut named: BTreeMap<String, (Level, State)> = BTreeMap::new();
        for (name, blob) in files {
            let Some(bumps) = read(blob) else {
                ships.unread += 1;
                let name = printable(name);
                self.gap(format!("{}: cannot read its bump file {name}", &id[..7]));
                continue;
            };
            let now = self.waiting.get(*name).map(|blob| read(blob));
            if let Some(None) = now {
                let name = printable(name);
                self.gap(format!("cannot read bump file {name} as it is now"));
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
                        new.insert((level, state));
                    }
                    Entry::Occupied(mut held) => {
                        let held = held.get_mut();
                        held.0 = held.0.max(level);
                        if state > held.1 {
                            held.1 = state;
                        }
                    }
                }
            }
        }
        let components = named.into_iter().map(|(name, (level, state))| {
            let state = match self.tags.first(Some(&name), id) {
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
                "no tag here holds it, and its bump file is gone or names it no more: ",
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
    let other = name == "README.md" || name.starts_with('_') || name.contains('/');
    (!other && name.strip_suffix(".md").is_some()).then_some(name)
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
    let mut texts = HashMap::new();
    let printed = scan::git_from(dir, &["cat-file", "--batch"], &lines(blobs))?;
    let mut rest = printed.as_slice();
    // `<blob> blob <size>`, the text and a line break, or `<blob> missing`.
    while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
        let about = String::from_utf8_lossy(&rest[..end]);
        rest = &rest[end + 1..];
        let mut words = about.split(' ');
        let blob = words.next().unwrap_or_default();
        let Some(size) = words.nth(1).and_then(|size| size.parse().ok()) else {
            continue;
        };
        let Some((text, after)) = rest.split_at_checked(size) else {
            break;
        };
        texts.insert(blob.to_owned(), String::from_utf8_lossy(text).into_owned());
        rest = after.get(1..).unwrap_or_default();
    }
    Ok(texts)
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

/// A repo's tags and the commits they hold.
#[derive(Default)]
struct Tags {
    /// Each tag's name and the commit it is on.
    all: Vec<(String, usize)>,
    /// Each commit's number, by id.
    commits: HashMap<String, usize>,
    /// Each commit's parents, by number.
    parents: Vec<Vec<usize>>,
    /// The tag of the first Release of a Component that holds each commit,
    /// for the Components asked about so far.
    first: HashMap<Option<String>, Vec<Option<usize>>>,
}

impl Tags {
    /// `tags` with their commits, in the history `git rev-list --parents`
    /// printed of them.
    fn of(tags: &[(&str, &str)], history: &str) -> Self {
        let mut read = Self::default();
        for line in history.lines() {
            let mut ids = line
                .split(' ')
                .map(|id| read.number(id))
                .collect::<Vec<_>>();
            if !ids.is_empty() {
                let commit = ids.remove(0);
                read.parents[commit] = ids;
            }
        }
        for (name, commit) in tags {
            let commit = read.number(commit);
            read.all.push(((*name).to_owned(), commit));
        }
        read
    }

    fn number(&mut self, id: &str) -> usize {
        if let Some(number) = self.commits.get(id) {
            return *number;
        }
        let number = self.parents.len();
        self.commits.insert(id.to_owned(), number);
        self.parents.push(Vec::new());
        number
    }

    /// The tag of the first Release of `component` that holds `commit`, or
    /// for `None` the first plain version tag.
    fn first(&mut self, component: Option<&str>, commit: &str) -> Option<&str> {
        let commit = *self.commits.get(commit)?;
        let component = component.map(str::to_owned);
        if !self.first.contains_key(&component) {
            let first = self.holders(component.as_deref());
            self.first.insert(component.clone(), first);
        }
        let tag = self.first.get(&component)?.get(commit).copied()??;
        Some(&self.all[tag].0)
    }

    /// The first of a Component's Releases to hold each commit.
    fn holders(&self, component: Option<&str>) -> Vec<Option<usize>> {
        let mut first = vec![None; self.parents.len()];
        for tag in self.releases(component) {
            self.mark(tag, &mut first);
        }
        first
    }

    /// The tags of a Component's Releases, lowest version first. Plain
    /// version tags are its own where no tag names it, and where one does,
    /// those from before the first that does.
    fn releases(&self, component: Option<&str>) -> Vec<usize> {
        let sorted = |component: Option<&str>| {
            let tags = self.all.iter().enumerate();
            let mut tags: Vec<(([u64; 3], bool), usize)> = tags
                .filter_map(|(at, (name, _))| Some((numbered(name, component)?, at)))
                .collect();
            tags.sort_unstable();
            tags
        };
        let named = component.map_or_else(Vec::new, |name| sorted(Some(name)));
        let mut plain = sorted(None);
        // A version's prereleases come before it.
        let earliest = named
            .iter()
            .min_by_key(|((version, pre), _)| (*version, !pre));
        if let Some((_, earliest)) = earliest {
            let mut before = vec![None; self.parents.len()];
            self.mark(*earliest, &mut before);
            let on = self.all[*earliest].1;
            plain.retain(|(_, tag)| {
                let commit = self.all[*tag].1;
                commit != on && before[commit].is_some()
            });
        }
        let releases = plain.into_iter().chain(named);
        let releases = releases.filter(|((_, pre), _)| !pre);
        releases.map(|(_, tag)| tag).collect()
    }

    /// Marks every commit `tag` holds that `marked` does not have yet.
    fn mark(&self, tag: usize, marked: &mut [Option<usize>]) {
        let mut next = vec![self.all[tag].1];
        while let Some(commit) = next.pop() {
            if marked[commit].is_none() {
                marked[commit] = Some(tag);
                next.extend(&self.parents[commit]);
            }
        }
    }
}

/// The version in `tag`, and whether it is a prerelease, which is no Release:
/// `component@1.2.3`, `component/v1.2.3` or `component-v1.2.3`, or for no
/// component `v1.2.3`.
fn numbered(tag: &str, component: Option<&str>) -> Option<([u64; 3], bool)> {
    let rest = match component {
        Some(component) => tag.strip_prefix(component)?.strip_prefix(['@', '/', '-'])?,
        None => tag,
    };
    let rest = rest.strip_prefix('v').unwrap_or(rest);
    let core = rest.split_once('-').map(|(core, _)| core);
    let mut parts = core.unwrap_or(rest).split('.');
    let mut next = || {
        let part = parts.next()?;
        let digits = part.bytes().all(|byte| byte.is_ascii_digit());
        part.parse().ok().filter(|_| digits)
    };
    let version = [next()?, next()?, next()?];
    parts.next().is_none().then_some((version, core.is_some()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_is_a_components_only_by_its_whole_name() {
        for tag in ["a-b@1.2.3", "a-b/v1.2.3", "a-b-v1.2.3", "a-b@v1.2.3"] {
            assert_eq!(
                numbered(tag, Some("a-b")),
                Some(([1, 2, 3], false)),
                "{tag}"
            );
            assert_eq!(numbered(tag, Some("a")), None, "{tag}");
            assert_eq!(numbered(tag, None), None, "{tag}");
        }
        let scoped = numbered("@x/ui@0.1.0", Some("@x/ui"));
        assert_eq!(scoped, Some(([0, 1, 0], false)));
        assert_eq!(numbered("v1.2.3", None), Some(([1, 2, 3], false)));
        assert_eq!(numbered("v1.2.3-rc.1", None), Some(([1, 2, 3], true)));
        for other in ["v1.2", "v1.2.3.4", "v1.2.+3", "nightly", "v..1"] {
            assert_eq!(numbered(other, None), None, "{other}");
        }
    }

    /// Commits `1` to `6` in a line, with `side` off `2`.
    const HISTORY: &str = "6 5\n5 4\n4 3\nside 2\n3 2\n2 1\n1\n";

    #[test]
    fn the_first_release_is_the_lowest_version_that_holds_the_commit() {
        let tags = [
            ("a@0.10.0", "5"),
            ("a@0.2.0", "3"),
            ("a@0.1.9", "side"),
            ("b@1.0.0", "4"),
            ("d@2.0.0-rc.1", "4"),
            ("v0.9.0", "4"),
        ];
        let mut tags = Tags::of(&tags, HISTORY);
        let mut first = |component, commit| tags.first(component, commit).map(str::to_owned);
        for (component, commit, tag) in [
            (Some("a"), "2", Some("a@0.1.9")),
            (Some("a"), "3", Some("a@0.2.0")),
            (Some("a"), "4", Some("a@0.10.0")),
            (Some("a"), "6", None),
            (Some("a"), "elsewhere", None),
            (Some("c"), "3", Some("v0.9.0")),
            // Its one tag is a prerelease, on the commit of the plain one.
            (Some("d"), "3", None),
            (None, "3", Some("v0.9.0")),
        ] {
            let told = first(component, commit);
            assert_eq!(told.as_deref(), tag, "{component:?} {commit}");
        }
    }

    #[test]
    fn plain_tags_from_before_a_components_first_are_its_own() {
        let tags = [
            ("v0.1.0", "1"),
            ("v0.2.0", "3"),
            ("a@0.3.0-rc.1", "4"),
            ("a@0.3.0", "5"),
            ("v9.0.0", "6"),
        ];
        let mut tags = Tags::of(&tags, HISTORY);
        let mut first = |commit| tags.first(Some("a"), commit).map(str::to_owned);
        for (commit, tag) in [
            ("1", Some("v0.1.0")),
            ("2", Some("v0.2.0")),
            ("4", Some("a@0.3.0")),
            ("6", None),
        ] {
            assert_eq!(first(commit).as_deref(), tag, "{commit}");
        }
    }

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
