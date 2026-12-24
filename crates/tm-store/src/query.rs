//! Compiles a resolved filter to one parameterized query over the projection.
//! Every field and set term is an `IN` or `NOT IN` subquery, the form that
//! stays correct for negation and will compose under `OR`.

use rusqlite::types::Value as Sql;
use tm_core::Scheme;
use tm_core::filter::{CategoryScope, Condition, Literal, Resolved, Sort, SortTarget, Target};
use tm_core::link::Readiness;
use tm_core::scheme::WAITING_ON;
use uuid::Uuid;

/// The collation every store connection registers for comparing people.
pub(crate) const FOLD: &str = "tm_fold";

/// The Link types that hold their target back, by how they hold it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Holding {
    /// While the Link's source is open.
    pub(crate) blocks: Vec<String>,
    /// While the source or any Issue below it is open.
    pub(crate) children: Vec<String>,
    /// Until the source is cancelled: the target is a fallback.
    pub(crate) failure: Vec<String>,
    /// What a fallback's source matches while it holds the fallback back:
    /// not cancelled, as [`crate::Schemes`] places each Issue's category.
    pub(crate) unfailed: Vec<Condition>,
    /// The reader's clock, against which a timer Gate holds (ADR 0023).
    pub(crate) now_ms: i64,
}

impl Holding {
    /// `scheme`'s holding types, with no `unfailed` conditions placed yet.
    pub(crate) fn of(scheme: &Scheme) -> Self {
        Self {
            blocks: scheme.link_type_ids(Readiness::Blocks),
            children: scheme.link_type_ids(Readiness::WaitsForChildren),
            failure: scheme.link_type_ids(Readiness::OnFailure),
            unfailed: Vec::new(),
            now_ms: 0,
        }
    }

    pub(crate) const fn at(mut self, now_ms: i64) -> Self {
        self.now_ms = now_ms;
        self
    }

    /// Every holding type, as a Link of it is stored.
    pub(crate) fn all(&self) -> Vec<String> {
        (self
            .blocks
            .iter()
            .chain(&self.children)
            .chain(&self.failure))
        .cloned()
        .collect()
    }

    /// The types whose Link's source alone holds its target back.
    pub(crate) fn direct(&self) -> Vec<String> {
        self.blocks.iter().chain(&self.failure).cloned().collect()
    }
}

/// SQL and its parameters, built side by side so placeholders stay in step.
#[derive(Default)]
struct Builder {
    sql: String,
    params: Vec<Sql>,
    /// The Link types that hold their target back, for terms that read them.
    holding: Holding,
}

impl Builder {
    fn push(&mut self, sql: &str) {
        self.sql.push_str(sql);
    }

    fn param(&mut self, value: Sql) {
        self.params.push(value);
        self.sql.push('?');
    }

    /// `IN (?, …)` for `types`.
    fn types_in(&mut self, types: &[String]) {
        self.push("IN (");
        for (i, link_type) in types.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            self.param(Sql::Text(link_type.clone()));
        }
        self.push(")");
    }

    /// `IN (?, …)` for the types that hold their target back while the
    /// source is open.
    fn holding_types(&mut self) {
        self.types_in(&self.holding.blocks.clone());
    }

    /// ` UNION SELECT src, dst, type FROM links …` for each fallback Link
    /// whose source still holds its target back, with `ends` placing the
    /// pair, or nothing without a fallback type.
    fn failure_pairs(&mut self, ends: impl FnOnce(&mut Self)) {
        if self.holding.failure.is_empty() {
            return;
        }
        let failure = self.holding.failure.clone();
        self.push(" UNION SELECT src, dst, type FROM links WHERE type ");
        self.types_in(&failure);
        self.push(" AND +src IN ");
        unfailed_ids(self);
        ends(self);
    }

    /// `(src, dst, type)` for each Issue a `waits_for_children` Link's
    /// source, or an Issue below it, holds back: one `src` per Issue in the
    /// subtree.
    fn below_pairs(&mut self) {
        let children = self.holding.children.clone();
        self.push("(WITH RECURSIVE below(root, id) AS (SELECT src, src FROM links WHERE type ");
        self.types_in(&children);
        self.push(
            " UNION SELECT below.root, c.id FROM below JOIN issues c ON c.parent_id = below.id) \
             SELECT below.id AS src, l.dst AS dst, l.type AS type FROM links l \
             JOIN below ON below.root = l.src WHERE l.type ",
        );
        self.types_in(&children);
        self.push(")");
    }

    /// `(?, ?, …)` for `values`.
    fn list(&mut self, values: &[Literal]) {
        self.push("(");
        for (i, value) in values.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            self.param(sql_value(value));
        }
        self.push(")");
    }

    /// `(VALUES (?, ?), …)` for (type, Status) pairs.
    fn pairs(&mut self, pairs: &[(String, String)]) {
        self.push("(VALUES ");
        for (i, (issue_type, status)) in pairs.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            self.push("(");
            self.param(Sql::Text(issue_type.clone()));
            self.push(", ");
            self.param(Sql::Text(status.clone()));
            self.push(")");
        }
        self.push(")");
    }
}

fn sql_value(value: &Literal) -> Sql {
    match value {
        Literal::Text(text) | Literal::Name(text) | Literal::Session(text) => {
            Sql::Text(text.clone())
        }
        Literal::Number(number) => Sql::Real(*number),
        Literal::Integer(integer) => Sql::Integer(*integer),
        Literal::Issue(id) | Literal::Shortlist(id) => Sql::Blob(id.as_bytes().to_vec()),
    }
}

/// The query for `resolved`: matching Issue ids in the requested order, with
/// creation and id breaking ties so pages are stable. `holding` are the Link
/// types that hold their target back.
pub(crate) fn compile(resolved: &Resolved, holding: Holding) -> (String, Vec<Sql>) {
    let mut b = Builder {
        holding,
        ..Builder::default()
    };
    b.push("SELECT id FROM issues WHERE ");
    if resolved.archived_named {
        b.push("1");
    } else {
        b.push("archived = 0");
    }
    for condition in &resolved.conditions {
        b.push(" AND ");
        condition_sql(&mut b, condition);
    }
    b.push(" ORDER BY ");
    if resolved.sorts.is_empty() {
        b.push("updated_ms DESC, ");
    }
    for sort in &resolved.sorts {
        sort_sql(&mut b, sort);
        b.push(", ");
    }
    b.push("created_ms, id");
    (b.sql, b.params)
}

/// [`crate::Store::ready`]'s queue among `todo`, with what only a snooze
/// keeps out of it marked `snoozed`.
pub(crate) fn ready(
    todo: &Resolved,
    open: &Resolved,
    holding: Holding,
    now_ms: i64,
) -> (String, Vec<Sql>) {
    let mut b = Builder {
        holding: holding.at(now_ms),
        ..Builder::default()
    };
    b.push("SELECT id, project, type, status, snooze_ms, ");
    snoozed_now(&mut b);
    b.push(" AS snoozed FROM issues WHERE archived = 0");
    for condition in &todo.conditions {
        b.push(" AND ");
        condition_sql(&mut b, condition);
    }
    b.push(" AND id NOT IN (SELECT issue_id FROM claims WHERE expires_ms IS NULL OR expires_ms > ");
    b.param(Sql::Integer(now_ms));
    b.push(")");
    b.push(" AND id NOT IN (SELECT issue_id FROM field_values WHERE field = ");
    b.param(Sql::Text(WAITING_ON.to_owned()));
    b.push(")");
    b.push(" AND NOT ");
    gated(&mut b);
    // Each candidate's own blockers by `links_by_dst`, each looked up by id:
    // listing every open Issue first cost most of the query at 10,000 Issues.
    // The innermost `issues` is its own scope, so the conditions' bare column
    // names read the blocker.
    b.push(" AND NOT EXISTS (SELECT 1 FROM links WHERE links.dst = issues.id AND links.type ");
    b.holding_types();
    b.push(" AND EXISTS (SELECT 1 FROM issues WHERE id = links.src AND archived = 0");
    for condition in &open.conditions {
        b.push(" AND ");
        condition_sql(&mut b, condition);
    }
    b.push("))");
    if !b.holding.children.is_empty() {
        b.push(" AND id NOT IN (SELECT p.dst FROM ");
        b.below_pairs();
        b.push(" p WHERE p.src IN ");
        open_ids(&mut b, &open.conditions);
        b.push(")");
    }
    if !b.holding.failure.is_empty() {
        let failure = b.holding.failure.clone();
        b.push(" AND id NOT IN (SELECT dst FROM links WHERE type ");
        b.types_in(&failure);
        b.push(" AND +src IN ");
        unfailed_ids(&mut b);
        b.push(")");
    }
    b.push(" ORDER BY priority DESC, created_ms, id");
    (b.sql, b.params)
}

/// Pairs of a `holding` type whose both ends match `open`, as (src, dst,
/// type), once per Link. The unary `+` keeps the ends out of index lookups,
/// so those Links are scanned once; otherwise the planner probes every pair.
pub(crate) fn open_blocks(open: &Resolved, holding: Holding) -> (String, Vec<Sql>) {
    let mut b = Builder {
        holding,
        ..Builder::default()
    };
    b.push("SELECT src, dst, type FROM links WHERE type ");
    b.holding_types();
    between_open(&mut b, &open.conditions);
    if !b.holding.children.is_empty() {
        b.push(" UNION SELECT src, dst, type FROM ");
        b.below_pairs();
        b.push(" WHERE 1");
        between_open(&mut b, &open.conditions);
    }
    b.failure_pairs(|b| {
        b.push(" AND +dst IN ");
        open_ids(b, &open.conditions);
    });
    (b.sql, b.params)
}

/// Whether any Link of a `holding` type joins `id` at either end.
pub(crate) fn holding_at(holding: Holding, id: Uuid) -> (String, Vec<Sql>) {
    let mut b = Builder {
        holding,
        ..Builder::default()
    };
    b.push("SELECT EXISTS (SELECT 1 FROM links WHERE type ");
    b.types_in(&b.holding.all());
    b.push(" AND (src = ");
    b.param(Sql::Blob(id.as_bytes().to_vec()));
    b.push(" OR dst = ");
    b.param(Sql::Blob(id.as_bytes().to_vec()));
    b.push("))");
    (b.sql, b.params)
}

fn between_open(b: &mut Builder, open: &[Condition]) {
    b.push(" AND +src IN ");
    open_ids(b, open);
    b.push(" AND +dst IN ");
    open_ids(b, open);
}

/// Pairs of a `holding` type whose holder is open, whatever the Issue it
/// holds back.
pub(crate) fn blocks_from_open(open: &Resolved, holding: Holding) -> (String, Vec<Sql>) {
    let mut b = Builder {
        holding,
        ..Builder::default()
    };
    b.push("SELECT src, dst, type FROM links WHERE type ");
    b.holding_types();
    b.push(" AND +src IN ");
    open_ids(&mut b, &open.conditions);
    if !b.holding.children.is_empty() {
        b.push(" UNION SELECT src, dst, type FROM ");
        b.below_pairs();
        b.push(" WHERE +src IN ");
        open_ids(&mut b, &open.conditions);
    }
    b.failure_pairs(|_| {});
    (b.sql, b.params)
}

/// `(SELECT id FROM issues WHERE …)`: unarchived Issues matching `open`. Its
/// own scope, so the conditions' bare column names read this `issues`.
fn open_ids(b: &mut Builder, open: &[Condition]) {
    b.push("(SELECT id FROM issues WHERE archived = 0");
    for condition in open {
        b.push(" AND ");
        condition_sql(b, condition);
    }
    b.push(")");
}

/// The Issues a fallback's source holds it back as: not cancelled, archived
/// or not, since archiving a source that succeeded is no failure.
fn unfailed_ids(b: &mut Builder) {
    b.push("(SELECT id FROM issues WHERE 1");
    for condition in b.holding.unfailed.clone() {
        b.push(" AND ");
        condition_sql(b, &condition);
    }
    b.push(")");
}

fn condition_sql(b: &mut Builder, condition: &Condition) {
    match condition {
        Condition::Match {
            target,
            values,
            negated,
        } => {
            let collate = if matches!(values.first(), Some(Literal::Name(_))) {
                format!(" COLLATE {FOLD}")
            } else {
                String::new()
            };
            match target {
                // A NULL column fails both IN and NOT IN, so an unset value is
                // matched explicitly by negation.
                Target::Column(column) if *negated => {
                    b.push(&format!("({column} IS NULL OR {column}{collate} NOT IN "));
                    b.list(values);
                    b.push(")");
                }
                Target::Column(column) | Target::IntColumn(column) => {
                    b.push(&format!(
                        "{column}{collate} {}IN ",
                        if *negated { "NOT " } else { "" }
                    ));
                    b.list(values);
                }
                Target::SchemeValue(field) => {
                    let column = match values.first() {
                        Some(Literal::Text(_) | Literal::Name(_)) => "txt",
                        _ => "num",
                    };
                    member_of(b, "field_values", field, *negated, |b| {
                        b.push(&format!(" AND {column}{collate} IN "));
                        b.list(values);
                    });
                }
                Target::Set(field) => member_of(b, "set_members", field, *negated, |b| {
                    b.push(" AND elem IN ");
                    b.list(values);
                }),
                Target::Shortlist => on_shortlist(b, *negated, |b| {
                    b.push(" AND m.shortlist IN ");
                    b.list(values);
                }),
                Target::Blockers => held_by(b, "dst", *negated, |b| {
                    b.push(" AND src IN ");
                    b.list(values);
                }),
                Target::Blocked => held_by(b, "src", *negated, |b| {
                    b.push(" AND dst IN ");
                    b.list(values);
                }),
                Target::Sessions => written_in(b, *negated, |b| any_session(b, values)),
                Target::Text => with_text(b, values, *negated),
                Target::Words(field) => with_words(b, field, values, *negated),
            }
        }
        Condition::Present { target, present } => match target {
            Target::Column(column) => {
                b.push(&format!(
                    "{column} IS {}NULL",
                    if *present { "NOT " } else { "" }
                ));
            }
            // Only priority reaches here, whose rank 0 (`none`) is its unset value.
            Target::IntColumn(column) => {
                b.push(&format!("{column} {} 0", if *present { "<>" } else { "=" }));
            }
            Target::SchemeValue(field) => member_of(b, "field_values", field, !present, |_| {}),
            Target::Set(field) => member_of(b, "set_members", field, !present, |_| {}),
            Target::Shortlist => on_shortlist(b, !present, |_| {}),
            Target::Blockers => held_by(b, "dst", !present, |_| {}),
            Target::Blocked => held_by(b, "src", !present, |_| {}),
            Target::Sessions => written_in(b, !present, |_| {}),
            // The resolver refuses has: and no: on text, and reads a field's
            // presence from its own target.
            Target::Text | Target::Words(_) => b.push("0"),
        },
        Condition::Is {
            blocked,
            blocking,
            snoozed,
            open,
            negated,
        } => {
            b.push(if *negated { "NOT (0" } else { "(0" });
            is_sql(b, (*blocked, *blocking), open);
            if let Some(unstarted) = snoozed {
                b.push(" OR (");
                snoozed_now(b);
                b.push(" AND id IN ");
                open_ids(b, unstarted);
                b.push(")");
            }
            b.push(")");
        }
        Condition::Category {
            scopes,
            include_unknown,
            negated,
        } => category_sql(b, scopes, *include_unknown, *negated),
    }
}

fn category_sql(b: &mut Builder, scopes: &[CategoryScope], include_unknown: bool, negated: bool) {
    // coalesce: an Issue with no Status has no category, so it is
    // outside every category rather than unknown to the comparison.
    b.push(if negated {
        "NOT coalesce("
    } else {
        "coalesce("
    });
    let named: Vec<Literal> = scopes
        .iter()
        .flat_map(|scope| scope.projects.iter().flatten())
        .map(|project| Literal::Text(project.clone()))
        .collect();
    if let [scope] = scopes
        && scope.projects.is_none()
    {
        in_category(b, scope, include_unknown);
    } else {
        for (i, scope) in scopes.iter().enumerate() {
            if i > 0 {
                b.push(" OR ");
            }
            if let Some(projects) = &scope.projects {
                b.push("(project IN ");
                let projects: Vec<Literal> = projects.iter().cloned().map(Literal::Text).collect();
                b.list(&projects);
            } else {
                b.push("(project NOT IN ");
                b.list(&named);
            }
            b.push(" AND (");
            in_category(b, scope, include_unknown);
            b.push("))");
        }
    }
    b.push(", 0)");
}

/// Whether the Issue's (type, Status) pair is in `scope`'s category.
fn in_category(b: &mut Builder, scope: &CategoryScope, include_unknown: bool) {
    let CategoryScope { pairs, known, .. } = scope;
    if pairs.is_empty() {
        b.push("0");
    } else {
        b.push("(type, status) IN ");
        b.pairs(pairs);
    }
    if include_unknown && known.is_empty() {
        b.push(" OR status IS NOT NULL");
    } else if include_unknown {
        b.push(" OR (status IS NOT NULL AND (type IS NULL OR (type, status) NOT IN ");
        b.pairs(known);
        b.push("))");
    }
}

/// `id [NOT] IN (SELECT issue_id FROM table WHERE field = ? …)`. Both tables
/// declare `issue_id NOT NULL`, which `NOT IN` needs to be correct.
fn member_of(
    b: &mut Builder,
    table: &str,
    field: &str,
    negated: bool,
    rest: impl FnOnce(&mut Builder),
) {
    b.push(&format!(
        "id {}IN (SELECT issue_id FROM {table} WHERE field = ",
        if negated { "NOT " } else { "" }
    ));
    b.param(Sql::Text(field.to_owned()));
    rest(b);
    b.push(")");
}

/// Pushes a `SELECT` of the Issues whose import source is one of `words`, or
/// ends in it after `system:`, matched without case. The index is named, as
/// a Snapshot's statistics may not lead SQLite to it.
fn imported_as(b: &mut Builder, words: &[&str]) {
    let tails = words.iter().flat_map(|word| {
        let after = word.split_once(':').map(|(_, tail)| tail);
        std::iter::once(*word)
            .chain(after)
            .map(|tail| [tail, *word])
    });
    b.push("SELECT o.issue_id FROM (");
    rows(
        b,
        tails.map(|row| row.map(|text| Sql::Text(text.to_owned()))),
    );
    b.push(
        ") w CROSS JOIN ops o INDEXED BY ops_by_import_id
         ON o.kind = 'create' AND o.source IS NOT NULL
           AND lower(substr(o.source, instr(o.source, ':') + 1)) = lower(w.column1)
           AND (w.column1 = w.column2 OR lower(o.source) = lower(w.column2))",
    );
}

/// [`imported_as`] alone, for one `word`.
pub(crate) fn by_import_id(word: &str) -> (String, Vec<Sql>) {
    let mut b = Builder::default();
    imported_as(&mut b, &[word]);
    (b.sql, b.params)
}

/// `VALUES (?, ?), …`, which SQLite does not limit as it does `UNION` arms.
fn rows(b: &mut Builder, rows: impl Iterator<Item = [Sql; 2]>) {
    for (n, [first, second]) in rows.enumerate() {
        b.push(if n == 0 { "VALUES (" } else { ", (" });
        b.param(first);
        b.push(", ");
        b.param(second);
        b.push(")");
    }
}

/// `id [NOT] IN` the Issues whose title, description or a comment not
/// retracted holds any of `values`, each a word or phrase, or that one names
/// by Key or import id. Every part gives a non-NULL Issue id, which `NOT IN`
/// needs.
fn with_text(b: &mut Builder, values: &[Literal], negated: bool) {
    let query = any_of(values);
    b.push(&format!(
        "id {}IN (SELECT issue_id FROM issue_text WHERE issue_text MATCH ",
        if negated { "NOT " } else { "" }
    ));
    b.param(Sql::Text(query.clone()));
    b.push(
        " UNION SELECT c.issue_id FROM comment_text t JOIN comments c ON c.op_id = t.op_id \
         WHERE comment_text MATCH ",
    );
    b.param(Sql::Text(query));
    b.push(" AND c.retracted = 0");
    let words: Vec<&str> = values
        .iter()
        .filter_map(|value| match value {
            Literal::Text(word) => Some(word.as_str()),
            _ => None,
        })
        .collect();
    let upper: Vec<String> = words.iter().map(|word| word.to_ascii_uppercase()).collect();
    let mut keys = (upper.iter())
        .filter_map(|word| tm_core::project::parse_issue_key(word))
        .map(|(key, number)| [Sql::Text(key.to_owned()), Sql::Integer(number)])
        .peekable();
    if keys.peek().is_some() {
        b.push(" UNION SELECT k.issue_id FROM (");
        rows(b, keys);
        b.push(
            ") w CROSS JOIN project_keys p ON p.key = w.column1
             CROSS JOIN keys k ON k.project = p.project AND k.number = w.column2",
        );
    }
    if !words.is_empty() {
        b.push(" UNION ");
        imported_as(b, &words);
    }
    b.push(")");
}

/// An FTS5 query matching any of `values`, each a string to FTS5, so its
/// operators and punctuation are words.
fn any_of(values: &[Literal]) -> String {
    let phrases: Vec<String> = values
        .iter()
        .filter_map(|value| match value {
            Literal::Text(text) => Some(format!("\"{}\"", text.replace('"', "\"\""))),
            _ => None,
        })
        .collect();
    phrases.join(" OR ")
}

/// `id [NOT] IN` the Issues whose `field` holds any of `values`: the title or
/// description through a column filter, a Scheme field through its own index.
fn with_words(b: &mut Builder, field: &str, values: &[Literal], negated: bool) {
    let not = if negated { "NOT " } else { "" };
    if matches!(field, "title" | "description") {
        b.push(&format!(
            "id {not}IN (SELECT issue_id FROM issue_text WHERE issue_text MATCH "
        ));
        b.param(Sql::Text(format!("{{{field}}} : ({})", any_of(values))));
    } else {
        b.push(&format!(
            "id {not}IN (SELECT issue_id FROM field_text WHERE field_text MATCH "
        ));
        b.param(Sql::Text(any_of(values)));
        b.push(" AND field = ");
        b.param(Sql::Text(field.to_owned()));
    }
    b.push(")");
}

/// `id [NOT] IN` the Issues an operation in a session wrote; `ops.issue_id`
/// is `NOT NULL`, which `NOT IN` needs.
fn written_in(b: &mut Builder, negated: bool, rest: impl FnOnce(&mut Builder)) {
    b.push(&format!(
        "id {}IN (SELECT issue_id FROM ops WHERE session IS NOT NULL",
        if negated { "NOT " } else { "" }
    ));
    rest(b);
    b.push(")");
}

/// ` AND (0 OR …)`: a session that is one of `values`, a value starting `…`
/// matching the end of one.
fn any_session(b: &mut Builder, values: &[Literal]) {
    b.push(" AND (0");
    for value in values {
        let Literal::Session(session) = value else {
            continue;
        };
        // Compared as text rather than LIKE, since a session id may hold `_`.
        if let Some(end) = session.strip_prefix('…') {
            b.push(" OR substr(session, -length(");
            b.param(Sql::Text(end.to_owned()));
            b.push(")) = ");
            b.param(Sql::Text(end.to_owned()));
        } else {
            b.push(" OR session = ");
            b.param(Sql::Text(session.clone()));
        }
    }
    b.push(")");
}

/// The unary `+` keeps the plan from starting at the open Issues, which far
/// outnumber the Gates.
pub(crate) fn holding_gates(open: &Resolved, now_ms: i64) -> (String, Vec<Sql>) {
    let mut b = Builder::default();
    b.push(
        "SELECT issue_id, op_id, until_ms, of FROM gates WHERE NOT lifted \
         AND (until_ms IS NULL OR until_ms > ",
    );
    b.param(Sql::Integer(now_ms));
    b.push(") AND +issue_id IN ");
    open_ids(&mut b, &open.conditions);
    b.push(" ORDER BY hlc, op_id");
    (b.sql, b.params)
}

/// `EXISTS` an open Gate on the Issue at the reader's clock.
fn gated(b: &mut Builder) {
    b.push(
        "EXISTS (SELECT 1 FROM gates WHERE gates.issue_id = issues.id AND NOT lifted \
         AND (until_ms IS NULL OR until_ms > ",
    );
    b.param(Sql::Integer(b.holding.now_ms));
    b.push("))");
}

/// 1 while the Issue's snooze holds, as [`tm_core::snooze::Snooze::holds`]
/// judges it, else 0, never null, so it can be negated.
fn snoozed_now(b: &mut Builder) {
    b.push(
        "coalesce(CASE snooze WHEN 'activity' THEN active_hlc <= snooze_hlc \
         ELSE snooze_ms > ",
    );
    b.param(Sql::Integer(b.holding.now_ms));
    b.push(" END, 0)");
}

/// ` OR …` for each of `blocked` and `blocking` asked.
fn is_sql(b: &mut Builder, (blocked, blocking): (bool, bool), open: &[Condition]) {
    if blocked {
        b.push(" OR ((");
        gated(b);
        // A question asked before Gates waits through `waiting_on` alone.
        b.push(" OR id IN (SELECT issue_id FROM field_values WHERE field = ");
        b.param(Sql::Text(WAITING_ON.to_owned()));
        b.push(")) AND id IN ");
        open_ids(b, open);
        b.push(")");
    }
    let blocks = b.holding.blocks.clone();
    for (asked, end) in [(blocked, "dst"), (blocking, "src")] {
        if asked {
            b.push(" OR ");
            linked(b, (end, &blocks), false, |b| between_open(b, open));
            if !b.holding.children.is_empty() {
                b.push(&format!(" OR id IN (SELECT {end} FROM "));
                b.below_pairs();
                b.push(" WHERE 1");
                between_open(b, open);
                b.push(")");
            }
            if !b.holding.failure.is_empty() {
                let failure = b.holding.failure.clone();
                b.push(&format!(" OR id IN (SELECT {end} FROM links WHERE type "));
                b.types_in(&failure);
                b.push(" AND +src IN ");
                unfailed_ids(b);
                b.push(" AND +dst IN ");
                open_ids(b, open);
                b.push(")");
            }
        }
    }
}

/// `id [NOT] IN (SELECT end FROM links WHERE type IN (types) …)`. Both ends
/// are `NOT NULL`, which `NOT IN` needs to be correct.
fn linked(
    b: &mut Builder,
    (end, types): (&str, &[String]),
    negated: bool,
    rest: impl FnOnce(&mut Builder),
) {
    b.push(&format!(
        "id {}IN (SELECT {end} FROM links WHERE type ",
        if negated { "NOT " } else { "" }
    ));
    b.types_in(types);
    rest(b);
    b.push(")");
}

/// [`linked`] for every holding type, adding as holders the Issues below a
/// `waits_for_children` Link's source; `rest` narrows both.
fn held_by(b: &mut Builder, end: &str, negated: bool, rest: impl Fn(&mut Builder)) {
    let all = b.holding.all();
    linked(b, (end, &all), negated, |b| {
        rest(b);
        if !b.holding.children.is_empty() {
            b.push(&format!(" UNION SELECT {end} FROM "));
            b.below_pairs();
            b.push(" WHERE 1");
            rest(b);
        }
    });
}

/// `id [NOT] IN` the Issues on a Short-list by ADR 0016's read rule: a live
/// list in the Issue's Project, and a rank. A membership the rule hides
/// reads as no list, so negation matches it.
fn on_shortlist(b: &mut Builder, negated: bool, rest: impl FnOnce(&mut Builder)) {
    b.push(&format!(
        "id {}IN (SELECT m.id FROM issues m JOIN shortlists l ON l.id = m.shortlist \
         AND l.deleted = 0 AND l.project = m.project WHERE m.shortlist_rank IS NOT NULL",
        if negated { "NOT " } else { "" }
    ));
    rest(b);
    b.push(")");
}

fn sort_sql(b: &mut Builder, sort: &Sort) {
    let direction = if sort.descending { "DESC" } else { "ASC" };
    let value = |b: &mut Builder, column: &str, field: &str| {
        b.push(&format!(
            "(SELECT {column} FROM field_values WHERE issue_id = issues.id AND field = "
        ));
        b.param(Sql::Text(field.to_owned()));
        b.push(")");
    };
    // Unset values sort last in either direction.
    match &sort.target {
        SortTarget::Column(column) => {
            b.push(&format!("{column} IS NULL, {column} {direction}"));
        }
        SortTarget::Rank(column) => {
            b.push(&format!("{column} = 0, {column} {direction}"));
        }
        SortTarget::Name(column) => {
            b.push(&format!(
                "{column} IS NULL, {column} COLLATE {FOLD} {direction}"
            ));
        }
        SortTarget::SchemeNumber(field)
        | SortTarget::SchemeText(field)
        | SortTarget::SchemeName(field) => {
            let (column, collate) = match sort.target {
                SortTarget::SchemeNumber(_) => ("num", String::new()),
                SortTarget::SchemeName(_) => ("txt", format!(" COLLATE {FOLD}")),
                _ => ("txt", String::new()),
            };
            value(b, column, field);
            b.push(" IS NULL, ");
            value(b, column, field);
            b.push(&format!("{collate} {direction}"));
        }
        SortTarget::SchemeOrder { field, order } => {
            value(b, "txt", field);
            b.push(" IS NULL");
            // A CASE needs at least one WHEN; with no options there is
            // nothing to order by beyond whether a value is set.
            if !order.is_empty() {
                b.push(", CASE ");
                value(b, "txt", field);
                for (rank, option) in order.iter().enumerate() {
                    b.push(" WHEN ");
                    b.param(Sql::Text(option.clone()));
                    b.push(&format!(" THEN {rank}"));
                }
                b.push(&format!(" ELSE {} END {direction}", order.len()));
            }
        }
    }
}
