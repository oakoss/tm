//! A repo's version tags, the commits they hold, and which of them was the
//! first Release of a Component to ship a change. Works from what git
//! printed, and runs nothing.

use std::collections::HashMap;

/// The bump files a commit still has, and the Components each still names;
/// `None` for one that cannot be read.
pub(crate) type Left = HashMap<String, Option<Vec<String>>>;

/// A tag whose name ends in a version: `name@1.2.3`, `name/v1.2.3` or
/// `name-v1.2.3`, or plain `v1.2.3`.
struct Tag {
    name: String,
    component: Option<String>,
    version: [u64; 3],
    /// A prerelease, such as `v1.2.3-rc.1`, is no Release.
    prerelease: bool,
    commit: usize,
    /// What it has yet to release.
    left: Left,
}

/// Whose Releases are meant.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) enum Whose {
    Anyones,
    /// Those of the plain version tags.
    Plain,
    Component(String),
}

#[derive(Default)]
pub(crate) struct Tags {
    all: Vec<Tag>,
    /// Each commit's number, by id.
    commits: HashMap<String, usize>,
    /// Each commit's parents, by number.
    parents: Vec<Vec<usize>>,
    /// The commits, each before its parents.
    order: Vec<usize>,
    /// The Releases asked about so far, the first to hold a commit first,
    /// and which that is for each commit.
    asked: HashMap<Whose, (Vec<usize>, Vec<Option<usize>>)>,
}

impl Tags {
    /// `tags` with the commit each is on, in the history that
    /// `git rev-list --topo-order --parents` printed of them. `left` has the
    /// bump files each commit still has.
    pub(crate) fn of(tags: &[(&str, &str)], history: &str, left: &HashMap<&str, Left>) -> Self {
        let mut read = Self::default();
        for line in history.lines() {
            let ids = line.split(' ').map(|id| read.number(id));
            let ids: Vec<usize> = ids.collect();
            if let Some((commit, parents)) = ids.split_first() {
                read.parents[*commit] = parents.to_vec();
                read.order.push(*commit);
            }
        }
        for (name, commit) in tags {
            let Some((component, version, prerelease)) = split(name) else {
                continue;
            };
            let on = read.number(commit);
            read.all.push(Tag {
                name: (*name).to_owned(),
                component: component.map(str::to_owned),
                version,
                prerelease,
                commit: on,
                left: left.get(commit).cloned().unwrap_or_default(),
            });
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

    /// The first Release of `whose` to hold `commit` and to have released one
    /// of its bump files `files`, which name the Component.
    pub(crate) fn first(&mut self, whose: &Whose, commit: &str, files: &[&str]) -> Option<&str> {
        self.find(whose, commit, files, |left| match (left, whose) {
            (Some(names), Whose::Component(name)) => names.contains(name),
            _ => true,
        })
    }

    /// The first Release of `whose` to hold `commit` and to have used up one
    /// of `files`, whatever they name.
    pub(crate) fn opener(&mut self, whose: &Whose, commit: &str, files: &[&str]) -> Option<&str> {
        self.find(whose, commit, files, |_| true)
    }

    /// The first Release of `whose` to hold `commit` that does not still have
    /// every one of `files`, by what `waits` says of one it has.
    fn find(
        &mut self,
        whose: &Whose,
        commit: &str,
        files: &[&str],
        waits: impl Fn(&Option<Vec<String>>) -> bool,
    ) -> Option<&str> {
        let commit = *self.commits.get(commit)?;
        if !self.asked.contains_key(whose) {
            let releases = self.releases(whose);
            let mut first = vec![None; self.parents.len()];
            for release in &releases {
                self.mark(*release, &mut first);
            }
            self.asked.insert(whose.clone(), (releases, first));
        }
        let (releases, first) = self.asked.get(whose)?;
        let holds = first[commit]?;
        let used_up = |tag: usize| {
            let left = |file: &&str| self.all[tag].left.get(*file).is_some_and(&waits);
            files.is_empty() || !files.iter().all(left)
        };
        let after = releases.iter().skip_while(|tag| **tag != holds);
        let shipped = after
            .copied()
            .find(|tag| used_up(*tag) && (*tag == holds || self.holds(*tag, commit)));
        Some(&self.all[shipped?].name)
    }

    /// The Releases of `whose`, the first to hold a commit first.
    fn releases(&self, whose: &Whose) -> Vec<usize> {
        let sorted = |component: Option<&str>| {
            let tags = self.all.iter().enumerate();
            let mut tags: Vec<usize> = tags
                .filter(|(_, tag)| tag.component.as_deref() == component)
                .map(|(at, _)| at)
                .collect();
            tags.sort_by_key(|at| self.all[*at].version);
            tags
        };
        let mut releases = match whose {
            Whose::Anyones => (0..self.all.len()).collect(),
            Whose::Plain => sorted(None),
            Whose::Component(name) => {
                let named = sorted(Some(name));
                let mut plain = sorted(None);
                if !named.is_empty() {
                    self.adopted(&mut plain, &named);
                }
                plain.extend(named);
                plain
            }
        };
        releases.retain(|at| !self.all[*at].prerelease);
        releases
    }

    /// Keeps the `plain` tags a Component had before its `named` ones: those
    /// made after none of them.
    fn adopted(&self, plain: &mut Vec<usize>, named: &[usize]) {
        let mut after = vec![false; self.parents.len()];
        for tag in named {
            after[self.all[*tag].commit] = true;
        }
        for commit in self.order.iter().rev() {
            after[*commit] |= self.parents[*commit].iter().any(|parent| after[*parent]);
        }
        plain.retain(|tag| !after[self.all[*tag].commit]);
    }

    /// Marks every commit `tag` holds where `marked` has no tag yet.
    fn mark(&self, tag: usize, marked: &mut [Option<usize>]) {
        let mut next = vec![self.all[tag].commit];
        while let Some(commit) = next.pop() {
            if marked[commit].is_none() {
                marked[commit] = Some(tag);
                next.extend(&self.parents[commit]);
            }
        }
    }

    fn holds(&self, tag: usize, commit: usize) -> bool {
        let mut marked = vec![None; self.parents.len()];
        self.mark(tag, &mut marked);
        marked[commit].is_some()
    }

    fn release(&self, name: &str) -> Option<&Tag> {
        (self.all.iter()).find(|tag| tag.name == name && !tag.prerelease)
    }

    /// Whose Release `name` is, for one that is a Release here.
    pub(crate) fn whose(&self, name: &str) -> Option<Whose> {
        let component = self.release(name)?.component.clone();
        Some(component.map_or(Whose::Plain, Whose::Component))
    }

    /// Whether the Release `asked` for covers `tag`: two tags of one version
    /// on one commit are one Release, and a plain one is that of every
    /// Component on its commit.
    pub(crate) fn covers(&self, asked: &str, tag: &str) -> bool {
        let (Some(asked), Some(tag)) = (self.release(asked), self.release(tag)) else {
            return false;
        };
        let same = asked.component == tag.component && asked.version == tag.version;
        asked.commit == tag.commit && (same || asked.component.is_none() && tag.component.is_some())
    }

    /// Up to three Releases most like `typed`: of its Component by version,
    /// else of its version, else the newest of a few Components.
    pub(crate) fn nearest(&self, typed: &str) -> Vec<&str> {
        let (component, version) = match split(typed) {
            Some((component, version, _)) => (component, Some(version)),
            None => (Some(typed), None),
        };
        let mut all: Vec<&Tag> = self.all.iter().filter(|tag| !tag.prerelease).collect();
        all.sort_by_key(|tag| (&tag.component, tag.version));
        let own = all.iter().copied();
        let own: Vec<&Tag> = own
            .filter(|tag| tag.component.as_deref() == component)
            .collect();
        let after = version.map_or(own.len(), |version| {
            own.partition_point(|tag| tag.version <= version)
        });
        let last = (after + 1).min(own.len());
        let mut near = own[last.saturating_sub(3)..last].to_vec();
        if near.is_empty() {
            let same = all.iter().copied();
            near = same.filter(|tag| Some(tag.version) == version).collect();
        }
        if near.is_empty() {
            let newest = all.chunk_by(|tag, next| tag.component == next.component);
            near = newest.filter_map(|tags| tags.last().copied()).collect();
        }
        near.iter().take(3).map(|tag| tag.name.as_str()).collect()
    }
}

/// The Component a version tag names, if it names one, its version, and
/// whether that is a prerelease.
fn split(tag: &str) -> Option<(Option<&str>, [u64; 3], bool)> {
    if let Some((version, prerelease)) = version(tag) {
        return Some((None, version, prerelease));
    }
    // A name may hold a `-`, and so may a prerelease, so that is tried last,
    // and from the left: `a@1.2.3-2027.1.1` is of `a`.
    ['@', '/', '-'].into_iter().find_map(|separator| {
        tag.match_indices(separator).find_map(|(at, _)| {
            let (version, prerelease) = version(&tag[at + 1..]).filter(|_| at > 0)?;
            Some((Some(&tag[..at]), version, prerelease))
        })
    })
}

/// A version such as `v1.2.3`, and whether it is a prerelease.
fn version(text: &str) -> Option<([u64; 3], bool)> {
    let text = text.strip_prefix('v').unwrap_or(text);
    let core = text.split_once('-').map(|(core, _)| core);
    let mut parts = core.unwrap_or(text).split('.');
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

    /// Commits `1` to `6` in a line, with `side` off `2`.
    const HISTORY: &str = "6 5\n5 4\n4 3\nside 2\n3 2\n2 1\n1\n";

    fn named(name: &str) -> Whose {
        Whose::Component(name.to_owned())
    }

    /// `tags` of [`HISTORY`], where a commit in `left` still has `one.md`,
    /// which names `a`.
    fn tags(tags: &[(&str, &str)], left: &[&'static str]) -> Tags {
        let one = || Left::from([("one.md".to_owned(), Some(vec!["a".to_owned()]))]);
        let left = left.iter().map(|commit| (*commit, one())).collect();
        Tags::of(tags, HISTORY, &left)
    }

    #[test]
    fn a_tag_names_its_component_and_version() {
        for (tag, component, version, prerelease) in [
            ("a-b@1.2.3", Some("a-b"), [1, 2, 3], false),
            ("a-b/v1.2.3", Some("a-b"), [1, 2, 3], false),
            ("a-b-v1.2.3", Some("a-b"), [1, 2, 3], false),
            ("@x/ui@0.1.0", Some("@x/ui"), [0, 1, 0], false),
            ("v1.2.3", None, [1, 2, 3], false),
            ("1.2.3", None, [1, 2, 3], false),
            ("v1.2.3-rc.1", None, [1, 2, 3], true),
            ("a@1.2.3-2027.1.1", Some("a"), [1, 2, 3], true),
            ("a-1.2.3-b@2.0.0", Some("a-1.2.3-b"), [2, 0, 0], false),
            ("a-v1.2.3-rc.1", Some("a"), [1, 2, 3], true),
        ] {
            assert_eq!(split(tag), Some((component, version, prerelease)), "{tag}");
        }
        for other in ["v1.2", "v1.2.3.4", "v1.2.+3", "nightly", "v..1", "@1.2.3"] {
            assert_eq!(split(other), None, "{other}");
        }
    }

    #[test]
    fn the_first_release_is_the_lowest_version_that_holds_the_commit() {
        let all = [
            ("a@0.10.0", "5"),
            ("a@0.2.0", "3"),
            ("a@0.1.9", "side"),
            ("b@1.0.0", "4"),
            ("d@2.0.0-rc.1", "4"),
            ("v0.9.0", "4"),
        ];
        let mut tags = tags(&all, &[]);
        for (whose, commit, tag) in [
            (named("a"), "2", Some("a@0.1.9")),
            (named("a"), "3", Some("a@0.2.0")),
            (named("a"), "4", Some("a@0.10.0")),
            (named("a"), "6", None),
            (named("a"), "elsewhere", None),
            (named("c"), "3", Some("v0.9.0")),
            // Its one tag is a prerelease, on the commit of the plain one.
            (named("d"), "3", None),
            (Whose::Plain, "3", Some("v0.9.0")),
        ] {
            assert_eq!(tags.first(&whose, commit, &[]), tag, "{commit}");
        }
    }

    #[test]
    fn a_prerelease_or_another_tag_releases_nothing() {
        let mut all = vec![("a@1.0.0-rc.1", "6"), ("nightly", "6"), ("b@0.1.0", "3")];
        assert_eq!(tags(&all, &[]).first(&Whose::Anyones, "4", &[]), None);
        all.push(("b@1.0.0", "5"));
        let mut tags = tags(&all, &[]);
        assert!(tags.first(&Whose::Anyones, "4", &[]).is_some());
        assert_eq!(tags.first(&Whose::Anyones, "6", &[]), None);
    }

    #[test]
    fn a_release_that_still_has_the_bump_file_did_not_ship_it() {
        let all = [
            ("a@0.1.0", "3"),
            ("a@0.1.1", "side"),
            ("a@0.2.0", "4"),
            ("a@0.3.0", "5"),
        ];
        let mut tags = tags(&all, &["3", "4"]);
        // a@0.1.1 has used the file up, but does not hold 3.
        assert_eq!(tags.first(&named("a"), "3", &["one.md"]), Some("a@0.3.0"));
        assert_eq!(tags.first(&named("a"), "1", &["one.md"]), Some("a@0.1.1"));
        assert_eq!(tags.first(&named("a"), "3", &["two.md"]), Some("a@0.1.0"));
        // It released one of them.
        let both = ["one.md", "two.md"];
        assert_eq!(tags.first(&named("a"), "3", &both), Some("a@0.1.0"));
        assert_eq!(tags.opener(&named("a"), "3", &["one.md"]), Some("a@0.3.0"));
        assert_eq!(tags.opener(&named("a"), "3", &[]), Some("a@0.1.0"));
    }

    #[test]
    fn a_bump_file_left_for_another_component_is_used_up() {
        let all = [("a@0.1.0", "3"), ("b@0.1.0", "3"), ("b@0.2.0", "4")];
        let mut first = tags(&all, &["3"]);
        assert_eq!(first.first(&named("b"), "2", &["one.md"]), Some("b@0.1.0"));
        assert_eq!(first.first(&named("a"), "2", &["one.md"]), None);
        // Nor is one known to be that cannot be read.
        let unread = Left::from([("one.md".to_owned(), None)]);
        let mut first = Tags::of(&all, HISTORY, &HashMap::from([("3", unread)]));
        assert_eq!(first.first(&named("b"), "2", &["one.md"]), Some("b@0.2.0"));
    }

    #[test]
    fn plain_tags_from_before_a_components_own_are_its_own() {
        let all = [
            ("v0.1.0", "1"),
            ("v0.2.0", "3"),
            ("a@0.3.0-rc.1", "4"),
            ("v0.2.5", "4"),
            ("a@0.3.0", "5"),
            ("v9.0.0", "6"),
            // Made after the move, on a line from before it.
            ("v0.2.9", "side"),
        ];
        let mut tags = tags(&all, &[]);
        for (commit, tag) in [
            ("1", Some("v0.1.0")),
            ("2", Some("v0.2.0")),
            ("3", Some("v0.2.0")),
            ("4", Some("a@0.3.0")),
            ("side", Some("v0.2.9")),
            ("6", None),
        ] {
            assert_eq!(tags.first(&named("a"), commit, &[]), tag, "{commit}");
        }
    }

    #[test]
    fn a_backport_moves_no_plain_tag() {
        let all = [
            ("v1.0.0", "1"),
            ("v1.1.0", "3"),
            ("a@1.2.0", "5"),
            ("a@1.0.1", "side"),
        ];
        let mut tags = tags(&all, &[]);
        assert_eq!(tags.first(&named("a"), "3", &[]), Some("v1.1.0"));
        assert_eq!(tags.first(&named("a"), "side", &[]), Some("a@1.0.1"));
    }

    #[test]
    fn a_plain_tag_made_after_a_components_own_is_not_its_own() {
        let all = [("a@0.1.0", "2"), ("v1.0.0", "5"), ("a@0.2.0", "6")];
        let mut tags = tags(&all, &[]);
        assert_eq!(tags.first(&named("a"), "4", &[]), Some("a@0.2.0"));
    }

    #[test]
    fn tags_of_one_version_on_one_commit_are_one_release() {
        let all = [
            ("v1.0.0", "3"),
            ("1.0.0", "3"),
            ("a@1.0.0", "3"),
            ("a-v1.0.0", "3"),
            ("a@1.1.0", "3"),
            ("b@1.0.0", "3"),
            ("a/1.0.0", "4"),
            ("v2.0.0", "3"),
            ("v3.0.0-rc.1", "3"),
        ];
        let tags = tags(&all, &[]);
        for (asked, tag, covers) in [
            ("a@1.0.0", "a-v1.0.0", true),
            ("v1.0.0", "1.0.0", true),
            ("v1.0.0", "b@1.0.0", true),
            ("v1.0.0", "v2.0.0", false),
            ("a@1.0.0", "v1.0.0", false),
            ("a@1.0.0", "a@1.1.0", false),
            ("a@1.0.0", "b@1.0.0", false),
            ("a@1.0.0", "a/1.0.0", false),
            ("v3.0.0-rc.1", "a@1.0.0", false),
        ] {
            assert_eq!(tags.covers(asked, tag), covers, "{asked} {tag}");
        }
    }

    #[test]
    fn a_name_that_is_no_release_is_answered_with_the_nearest() {
        let all = [
            "a@0.1.0",
            "a@0.2.0",
            "a@0.3.0",
            "a@0.10.0",
            "a-b@0.9.0",
            "a-b@1.0.0",
            "v2.0.0",
            "z@0.0.1",
            "a@0.2.4-rc.1",
        ];
        let tags = tags(&all.map(|tag| (tag, "1")), &[]);
        for (typed, near) in [
            ("a@0.2.5", &["a@0.1.0", "a@0.2.0", "a@0.3.0"][..]),
            ("a@v0.3.0", &["a@0.2.0", "a@0.3.0", "a@0.10.0"]),
            ("a@9.0.0", &["a@0.2.0", "a@0.3.0", "a@0.10.0"]),
            ("a@0.0.1", &["a@0.1.0"]),
            ("a", &["a@0.2.0", "a@0.3.0", "a@0.10.0"]),
            ("2.0.0", &["v2.0.0"]),
            ("c@1.0.0", &["a-b@1.0.0"]),
            ("c", &["v2.0.0", "a@0.10.0", "a-b@1.0.0"]),
        ] {
            assert_eq!(tags.nearest(typed), near, "{typed}");
        }
        assert_eq!(Tags::default().nearest("v1.0.0"), Vec::<&str>::new());
    }
}
