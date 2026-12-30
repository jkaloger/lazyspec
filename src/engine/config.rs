pub(crate) mod extends;

use crate::engine::document::Status;
use anyhow::{bail, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

pub use extends::Extends;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

impl Severity {
    /// How this severity is written on an `[[edges]]` row, and read back
    /// wherever one is shown.
    pub fn as_str(&self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
        }
    }
}

/// A role in context traversal. `Chain` is the parent-child DAG walked by
/// `resolve_chain`/`resolve_forest`; `Related` is the symmetric depth-bounded
/// neighbourhood.
///
/// Two declarations assign the role, and they do not union. On [`EdgeDef`] it
/// names the role for the triple that row selects -- source type, relationship,
/// target type -- and for no other; on [`RelationshipDef`] it is the blanket
/// fallback, read only for relationships no `[[edges]]` row assigns a role to.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Traversal {
    Chain,
    Related,
}

impl Traversal {
    /// How this role is written on an `[[edges]]` row, and read back wherever
    /// one is shown.
    pub fn as_str(&self) -> &'static str {
        match self {
            Traversal::Chain => "chain",
            Traversal::Related => "related",
        }
    }
}

/// One entry in the `[[edges]]` block: a directed edge kind in the document DAG
/// (RFC-067). `from` names the source type, `to` the permitted target types,
/// `via` the relationship that realizes the edge. `required` is the severity of
/// a finding when the edge is absent; `None` means the edge is legal but not
/// demanded. `traversal` is the walk this edge joins (ADR-030); `None` means
/// this row names no role, leaving the triple to any other matching row.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
pub struct EdgeDef {
    pub name: String,
    #[schemars(with = "TypeSelectorRepr")]
    pub from: TypeSelector,
    #[schemars(with = "TypeSelectorRepr")]
    pub to: TypeSelector,
    #[schemars(with = "RelSelectorRepr")]
    pub via: RelSelector,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<Severity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traversal: Option<Traversal>,
}

impl EdgeDef {
    /// True iff this row's `via` and `to` cover a concrete relation, leaving
    /// `from` to the caller. ADR-031's question is about a triple, but nothing
    /// asks it that way: `from` gates a whole document, and only then does each
    /// of its relations get asked about `via` and `to`. A wildcard position
    /// matches any name; a type set matches its members.
    pub(crate) fn matches_target(&self, via: &str, to: &str) -> bool {
        self.via.matches(via) && self.to.matches(to)
    }

    /// How specific this row is: how many of `from`, `to`, `via` name something
    /// rather than wildcarding, 0 through 3. ADR-031 orders requiredness by
    /// this score; the only score comparison made so far is between two
    /// overlapping rows at load, where equal scores make a disagreement
    /// unresolvable and so an error.
    ///
    /// ADR-031 §Consequences accepts that this is coarse. A named position
    /// scores one whether it lists one type or six, and every position weighs
    /// the same, so `from = "iteration", to = "*"` and `from = "*", to =
    /// ["story"]` both score one: they tie, and a tie that disagrees is
    /// rejected at load rather than resolved by an unpredictable rule.
    pub(crate) fn specificity(&self) -> usize {
        [
            self.from.is_concrete(),
            self.to.is_concrete(),
            self.via.is_concrete(),
        ]
        .into_iter()
        .filter(|concrete| *concrete)
        .count()
    }

    /// True iff some one concrete edge is covered by both rows, which is the
    /// case exactly when all three positions intersect.
    pub(crate) fn overlaps(&self, other: &Self) -> bool {
        self.from.intersects(&other.from)
            && self.via.intersects(&other.via)
            && self.to.intersects(&other.to)
    }
}

/// ADR-031 keeps `name` mandatory on an edge so an error can identify a row by
/// it, and `config_write` addresses rows by name when it reconciles `[[edges]]`.
/// Neither reader survives a name that is empty or one two rows share, so both
/// are refused here rather than worked around at either.
fn reject_edge_name_collisions(edges: &[EdgeDef]) -> Result<()> {
    for (index, edge) in edges.iter().enumerate() {
        if edge.name.is_empty() {
            bail!(
                "[[edges]] row {} declares an empty `name`; a row is addressed by its name, so \
                 give it one",
                index + 1
            );
        }
        let duplicate = edges[index + 1..]
            .iter()
            .position(|other| other.name == edge.name);
        if let Some(offset) = duplicate {
            bail!(
                "[[edges]] rows {} and {} are both named \"{}\"; a row is addressed by its name, \
                 so rename one of them",
                index + 1,
                index + offset + 2,
                edge.name
            );
        }
    }
    Ok(())
}

/// ADR-031: requiredness comes from the most specific matching row that states
/// it, so two rows that can match one concrete edge at equal specificity and
/// state *different* severities have no resolution. A row that omits `required`
/// states no requiredness at all, so it ties with nothing — absence is not a
/// disagreement. The error names both rows, which is why `name` is mandatory on
/// an edge.
fn reject_requiredness_ties(edges: &[EdgeDef]) -> Result<()> {
    for (index, edge) in edges.iter().enumerate() {
        let Some(severity) = &edge.required else {
            continue;
        };
        for other in &edges[index + 1..] {
            let Some(other_severity) = &other.required else {
                continue;
            };
            if severity == other_severity
                || edge.specificity() != other.specificity()
                || !edge.overlaps(other)
            {
                continue;
            }
            bail!(
                "edges \"{}\" ({}) and \"{}\" ({}) can both match the same edge and are equally \
                 specific, so neither wins: make one of them more specific, or have them agree",
                edge.name,
                requiredness_spelling(severity),
                other.name,
                requiredness_spelling(other_severity),
            );
        }
    }
    Ok(())
}

/// How a row's requiredness reads back to whoever wrote the TOML.
fn requiredness_spelling(required: &Severity) -> &'static str {
    match required {
        Severity::Error => "required = \"error\"",
        Severity::Warning => "required = \"warning\"",
    }
}

/// ADR-031: traversal composes — an edge walks if any matching row gives it a
/// role — so two rows that can match one concrete edge and name *different*
/// roles cannot both be honoured. Unlike requiredness there is no
/// most-specific-wins fallback to appeal to, so specificity is not consulted:
/// a concrete row disagreeing with a wildcard row is as unresolvable as a tie.
/// A row that omits `traversal` names no role and so disagrees with nothing.
fn reject_traversal_disagreements(edges: &[EdgeDef]) -> Result<()> {
    for (index, edge) in edges.iter().enumerate() {
        let Some(traversal) = edge.traversal else {
            continue;
        };
        for other in &edges[index + 1..] {
            let Some(other_traversal) = other.traversal else {
                continue;
            };
            if traversal == other_traversal || !edge.overlaps(other) {
                continue;
            }
            bail!(
                "edges \"{}\" ({}) and \"{}\" ({}) can both match the same edge and give it \
                 different traversal roles: traversal composes rather than resolving by \
                 specificity, so make them agree, or narrow one so they cannot both match",
                edge.name,
                traversal_spelling(traversal),
                other.name,
                traversal_spelling(other_traversal),
            );
        }
    }
    Ok(())
}

/// How a row's traversal role reads back to whoever wrote the TOML.
fn traversal_spelling(traversal: Traversal) -> &'static str {
    match traversal {
        Traversal::Chain => "traversal = \"chain\"",
        Traversal::Related => "traversal = \"related\"",
    }
}

/// An `[[edges]]` row as written, before `via` has been checked. Serde's own
/// "missing field `via`" names neither the offending edge nor `"*"` as the way
/// to spell "any relationship", so the field is optional here and
/// [`Config::parse`] reports its absence instead.
#[derive(Deserialize)]
struct RawEdgeDef {
    name: String,
    from: TypeSelector,
    to: TypeSelector,
    via: Option<RelSelector>,
    #[serde(default)]
    required: Option<Severity>,
    #[serde(default)]
    traversal: Option<Traversal>,
}

/// The wildcard spelling of any edge position (ADR-031).
pub(crate) const WILDCARD: &str = "*";

/// How a set of names on an edge position reads back to whoever wrote it: a
/// lone name bare, exactly as `to_toml` re-emits it, and anything else as the
/// list it was written as. The empty set falls out of the list arm as `[]`,
/// which is the point -- a position that names nothing matches nothing, and
/// spelling that `*` would say the row does the reverse of what it does.
fn names_spelling(names: &[String]) -> String {
    match names {
        [only] => only.clone(),
        many => format!("[{}]", many.join(", ")),
    }
}

/// A type position on an `[[edges]]` row (`from`, `to`). `"*"` is [`Any`]; a
/// bare type name and a one-element list are the same selector, so the pair
/// re-emits as the bare name.
///
/// [`Any`]: TypeSelector::Any
#[derive(Debug, Clone, PartialEq)]
pub enum TypeSelector {
    Any,
    Types(Vec<String>),
}

/// The one rule for turning a set of written names into a selector, shared by
/// both positions' constructors. A lone `"*"` is the wildcard; `"*"` beside a
/// name is neither, and the loader refuses it inside a list, so it is refused
/// here -- at the surface that assembled it, before anything is written.
fn fold_wildcard(names: &[String]) -> Result<bool> {
    if names == [WILDCARD] {
        return Ok(true);
    }
    if names.iter().any(|name| name == WILDCARD) {
        bail!(
            "edge position {} mixes the wildcard with names: \"{}\" is a whole position, not one \
             member of a set, so write either \"{}\" alone or the names it allows",
            names_spelling(names),
            WILDCARD,
            WILDCARD
        );
    }
    Ok(false)
}

impl TypeSelector {
    /// A type position assembled from written names -- repeated CLI flags, a
    /// TUI picker's set -- rather than deserialized from TOML. Folds the lone
    /// wildcard the way [`Deserialize`] folds a bare `"*"`, so the two
    /// producers cannot disagree about what `*` means.
    ///
    /// [`Deserialize`]: serde::Deserialize
    pub fn from_names(names: Vec<String>) -> Result<Self> {
        if fold_wildcard(&names)? {
            return Ok(TypeSelector::Any);
        }
        Ok(TypeSelector::Types(names))
    }

    /// The declared type names this selector spells out. [`TypeSelector::Any`]
    /// spells out none: it matches by wildcard rather than by naming a type, so
    /// the declared-type check has nothing to look up.
    pub fn names(&self) -> &[String] {
        match self {
            TypeSelector::Any => &[],
            TypeSelector::Types(names) => names,
        }
    }

    /// How this position reads back: the wildcard as the `"*"` its author
    /// wrote, a set by its names. Shared by every surface that shows an edge --
    /// the `init` DAG summary and the TUI settings panel -- so the two cannot
    /// spell one row two ways.
    pub fn spelling(&self) -> String {
        match self {
            TypeSelector::Any => WILDCARD.to_string(),
            TypeSelector::Types(names) => names_spelling(names),
        }
    }

    /// True iff this position covers the concrete type `type_name`.
    pub(crate) fn matches(&self, type_name: &str) -> bool {
        match self {
            TypeSelector::Any => true,
            TypeSelector::Types(names) => names.iter().any(|name| name == type_name),
        }
    }

    /// True iff this position names types rather than matching by wildcard.
    fn is_concrete(&self) -> bool {
        match self {
            TypeSelector::Any => false,
            TypeSelector::Types(_) => true,
        }
    }

    /// True iff some one concrete type is covered by both positions.
    fn intersects(&self, other: &Self) -> bool {
        match (self, other) {
            (TypeSelector::Any, _) | (_, TypeSelector::Any) => true,
            (TypeSelector::Types(ours), TypeSelector::Types(theirs)) => {
                ours.iter().any(|name| theirs.contains(name))
            }
        }
    }
}

/// The `via` position on an `[[edges]]` row. `"*"` is [`Any`]; a bare
/// relationship name and a one-element list are the same selector, so the pair
/// re-emits as the bare name. A set is a disjunction over its members (ADR-032),
/// exactly as a type position is.
///
/// [`Any`]: RelSelector::Any
#[derive(Debug, Clone, PartialEq)]
pub enum RelSelector {
    Any,
    Named(Vec<String>),
}

impl RelSelector {
    /// [`TypeSelector::from_names`] for the `via` position, which no surface
    /// offers a picker for: repeated `--via` flags, the wizard's prompt and the
    /// settings panel's comma editor can each type a wildcard beside a name, so
    /// this is where all three are refused.
    pub fn from_names(names: Vec<String>) -> Result<Self> {
        if fold_wildcard(&names)? {
            return Ok(RelSelector::Any);
        }
        Ok(RelSelector::Named(names))
    }

    /// The declared relationship names this selector spells out.
    /// [`RelSelector::Any`] spells out none: it matches by wildcard rather than
    /// by naming a relationship, so the declared-relationship check has nothing
    /// to look up.
    pub fn names(&self) -> &[String] {
        match self {
            RelSelector::Any => &[],
            RelSelector::Named(names) => names,
        }
    }

    /// How this position reads back, on the same terms a type position does
    /// ([`TypeSelector::spelling`]).
    pub fn spelling(&self) -> String {
        match self {
            RelSelector::Any => WILDCARD.to_string(),
            RelSelector::Named(names) => names_spelling(names),
        }
    }

    /// True iff this position covers the concrete relationship `rel_name`.
    pub(crate) fn matches(&self, rel_name: &str) -> bool {
        match self {
            RelSelector::Any => true,
            RelSelector::Named(names) => names.iter().any(|name| name == rel_name),
        }
    }

    /// True iff this position names a relationship rather than matching by
    /// wildcard.
    fn is_concrete(&self) -> bool {
        match self {
            RelSelector::Any => false,
            RelSelector::Named(_) => true,
        }
    }

    /// True iff some one concrete relationship is covered by both positions.
    fn intersects(&self, other: &Self) -> bool {
        match (self, other) {
            (RelSelector::Any, _) | (_, RelSelector::Any) => true,
            (RelSelector::Named(ours), RelSelector::Named(theirs)) => {
                ours.iter().any(|name| theirs.contains(name))
            }
        }
    }
}

/// The TOML spellings of a type position: `"*"`, a bare type name, or a list of
/// type names.
// Doubles as the serde and schema shape for `TypeSelector`; the doc comment
// above is the `description` the emitted JSON schema carries.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
enum TypeSelectorRepr {
    One(String),
    Many(Vec<String>),
}

/// The TOML spellings of the `via` position: `"*"`, a bare relationship name, or
/// a list of relationship names.
// Carries the serde and schema shape for `RelSelector`; the doc comment above is
// the `description` the emitted JSON schema carries.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
enum RelSelectorRepr {
    One(String),
    Many(Vec<String>),
}

impl Serialize for TypeSelector {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match self {
            TypeSelector::Any => WILDCARD.serialize(serializer),
            TypeSelector::Types(names) => match names.as_slice() {
                [only] => only.serialize(serializer),
                many => many.serialize(serializer),
            },
        }
    }
}

impl<'de> Deserialize<'de> for TypeSelector {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Ok(match TypeSelectorRepr::deserialize(deserializer)? {
            TypeSelectorRepr::One(name) if name == WILDCARD => TypeSelector::Any,
            TypeSelectorRepr::One(name) => TypeSelector::Types(vec![name]),
            TypeSelectorRepr::Many(names) => TypeSelector::Types(names),
        })
    }
}

impl Serialize for RelSelector {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match self {
            RelSelector::Any => WILDCARD.serialize(serializer),
            RelSelector::Named(names) => match names.as_slice() {
                [only] => only.serialize(serializer),
                many => many.serialize(serializer),
            },
        }
    }
}

impl<'de> Deserialize<'de> for RelSelector {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Ok(match RelSelectorRepr::deserialize(deserializer)? {
            RelSelectorRepr::One(name) if name == WILDCARD => RelSelector::Any,
            RelSelectorRepr::One(name) => RelSelector::Named(vec![name]),
            RelSelectorRepr::Many(names) => RelSelector::Named(names),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum NumberingStrategy {
    #[default]
    Incremental,
    Sqids,
    Reserved,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
pub struct SqidsConfig {
    pub salt: String,
    #[serde(default = "default_sqids_min_length")]
    pub min_length: u8,
}

fn default_sqids_min_length() -> u8 {
    3
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ReservedFormat {
    Incremental,
    Sqids,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
pub struct ReservedConfig {
    #[serde(default = "default_reserved_remote")]
    pub remote: String,
    pub format: ReservedFormat,
    #[serde(default = "default_reserved_max_retries")]
    pub max_retries: u8,
}

fn default_reserved_remote() -> String {
    "origin".to_string()
}

fn default_reserved_max_retries() -> u8 {
    5
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash, Default, JsonSchema)]
pub enum StoreBackend {
    #[default]
    #[serde(rename = "filesystem")]
    Filesystem,
    #[serde(rename = "github-issues")]
    GithubIssues,
    #[serde(rename = "github-milestones")]
    GithubMilestones,
    #[serde(rename = "github-projects")]
    GithubProjects,
    #[serde(rename = "git-ref")]
    GitRef,
    #[serde(rename = "clickup-tasks")]
    ClickupTasks,
    #[serde(rename = "git")]
    Git,
}

impl fmt::Display for StoreBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreBackend::Filesystem => write!(f, "filesystem"),
            StoreBackend::GithubIssues => write!(f, "github-issues"),
            StoreBackend::GithubMilestones => write!(f, "github-milestones"),
            StoreBackend::GithubProjects => write!(f, "github-projects"),
            StoreBackend::GitRef => write!(f, "git-ref"),
            StoreBackend::ClickupTasks => write!(f, "clickup-tasks"),
            StoreBackend::Git => write!(f, "git"),
        }
    }
}

impl StoreBackend {
    /// The lifecycle a remote store dictates for a type that declares none. GitHub
    /// issues and milestones are `open`/`closed`; the empty edge set leaves the
    /// pair unconstrained, so the DAG is bidirectional (reopen is a valid move) and
    /// `first_active_status`/`terminal_status` resolve to `open`/`closed`. Stores
    /// whose status is authored locally (`filesystem`, `git-ref`) or captured from
    /// the remote per-list at sync time (`clickup-tasks` persists its own derived
    /// lifecycle) return `None`.
    pub fn canonical_lifecycle(&self) -> Option<Lifecycle> {
        match self {
            StoreBackend::GithubIssues | StoreBackend::GithubMilestones => Some(Lifecycle {
                states: vec!["open".to_string(), "closed".to_string()],
                edges: Vec::new(),
            }),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Authorship {
    Human,
    #[default]
    Assisted,
    Generated,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct Edge {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default, JsonSchema)]
pub struct Lifecycle {
    #[serde(default)]
    pub states: Vec<String>,
    #[serde(default)]
    pub edges: Vec<Edge>,
}

impl Lifecycle {
    /// The status a freshly-created document is born into: the first declared
    /// lifecycle state, or `draft` when the lifecycle declares none. Every
    /// store's create path (fs, git-ref, github) seeds from this single source
    /// so a doc is always born inside its own lifecycle.
    pub fn seed_status(&self) -> &str {
        self.states.first().map(String::as_str).unwrap_or("draft")
    }

    /// The lifecycle state a remote-`open` GitHub issue/milestone maps to on the
    /// sync read path: the type's first active state, which is the birth/seed
    /// state (`states[0]`). Shares its derivation with [`seed_status`] so a doc's
    /// open state and its birth state always agree. Falls back to `draft` when
    /// the lifecycle declares no states. The single source both this iteration's
    /// read mapping and ITERATION-319's write-through close derive from.
    pub fn first_active_status(&self) -> &str {
        self.seed_status()
    }

    /// The terminal lifecycle state a remote-`closed` GitHub issue/milestone maps
    /// to on the sync read path: the end of the lifecycle's *main forward path*.
    /// Starting at the first declared state we follow the first declared
    /// non-wildcard outgoing edge from each state until reaching a state with no
    /// such edge -- that state is terminal. For the default lifecycle
    /// (draft->review->accepted->in-progress->complete, plus `review->rejected`
    /// and `* -> superseded`) this is `complete`, never the branch terminals
    /// `rejected`/`superseded`. The universal `* -> X` wildcard edge is never
    /// followed, so a terminal reachable only by wildcard (e.g. `superseded`) is
    /// never selected. With no declared edges the lifecycle is unconstrained and
    /// the last declared state is terminal; falls back to `complete` when the
    /// lifecycle declares no states. Reused unchanged by ITERATION-319's
    /// write-through close.
    pub fn terminal_status(&self) -> &str {
        if self.states.is_empty() {
            return "complete";
        }
        if self.edges.is_empty() {
            return self.states.last().map(String::as_str).unwrap_or("complete");
        }
        let mut current = self.states[0].as_str();
        let mut visited = vec![current];
        while let Some(next) = self
            .edges
            .iter()
            .find(|e| e.from == current && e.to != current)
            .map(|e| e.to.as_str())
        {
            if visited.contains(&next) {
                break;
            }
            current = next;
            visited.push(next);
        }
        current
    }

    /// True iff a `from -> to` transition is permitted. With no declared edges
    /// the lifecycle is unconstrained: any move between declared states is
    /// allowed. Otherwise the transition must match a declared edge; a `*` edge
    /// source matches any `from`, so `* -> rejected` permits the move from any
    /// state.
    pub fn has_edge(&self, from: &str, to: &str) -> bool {
        if self.edges.is_empty() {
            return self.states.iter().any(|s| s == to);
        }
        self.edges
            .iter()
            .any(|e| (e.from == from || e.from == "*") && e.to == to)
    }

    /// The set of states reachable from `from`. With no declared edges every
    /// other declared state is reachable. Otherwise it is the declared edge
    /// targets (including wildcard targets). Used to report the allowed moves
    /// when a transition is rejected.
    pub fn targets_from(&self, from: &str) -> Vec<&str> {
        if self.edges.is_empty() {
            return self
                .states
                .iter()
                .map(String::as_str)
                .filter(|s| *s != from)
                .collect();
        }
        self.edges
            .iter()
            .filter(|e| e.from == from || e.from == "*")
            .map(|e| e.to.as_str())
            .collect()
    }
}

/// The declared kind of a custom frontmatter attribute. `Str` serializes as
/// `"string"`; the rest map to their lowercase name.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AttrKind {
    Int,
    Float,
    #[serde(rename = "string")]
    Str,
    Enum,
    Date,
    Bool,
}

/// One declared custom attribute on a document type: its frontmatter key
/// (`name`), its `kind`, whether it is `required`, and for `enum` kinds the
/// permitted `values`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct AttrDef {
    pub name: String,
    pub kind: AttrKind,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub values: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
pub struct TypeDef {
    /// The type's canonical singular name, used as its identifier in commands,
    /// relationships, and edges (e.g. `rfc`, `story`).
    pub name: String,
    /// The plural label shown in the TUI and used for grouping (e.g. `rfcs`).
    pub plural: String,
    /// The directory this type's documents live in, relative to the project
    /// root (e.g. `docs/rfcs`). Directories derive entirely from each type's
    /// own `dir`; there is no separate `[directories]` table.
    pub dir: String,
    /// The uppercase ID prefix for this type's document IDs (e.g. `RFC` yields
    /// `RFC-001`).
    pub prefix: String,
    /// An optional glyph shown beside this type in the TUI (e.g. `●`).
    pub icon: Option<String>,
    /// How new document numbers are assigned for this type: `incremental`
    /// (default), `sqids`, or `reserved`. See the `[numbering]` sections for
    /// the `sqids`/`reserved` configuration each strategy requires.
    #[serde(default)]
    pub numbering: NumberingStrategy,
    /// When true, documents of this type are authored as `PREFIX-n-slug/index.md`
    /// inside their own subdirectory rather than as a flat `.md` file.
    #[serde(default)]
    pub subdirectory: bool,
    /// The storage backend for this type's documents: `filesystem` (default),
    /// `github-issues`, `github-milestones`, `github-projects`, `git-ref`,
    /// `clickup-tasks`, or `git`.
    #[serde(default)]
    pub store: StoreBackend,
    /// The clone URL of the repository holding this type's documents. Required
    /// when `store = "git"`, rejected on every other store; `dir` is then
    /// relative to the clone root (RFC-072 "The git store").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// The branch checked out in the `git` store's clone. Absent means the
    /// remote's default branch. Only valid beside `remote`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// When true, this type holds at most one document (e.g. a project
    /// convention), so `create` and numbering treat it as a singleton.
    #[serde(default)]
    pub singleton: bool,
    /// The name of another declared type that contains this one, if any. This
    /// type's documents live under that type's `dir` and share its store
    /// backend, and that type must be a `singleton`; `validate` reports
    /// `ParentTypeNotSingleton` and `ParentTypeViolation` otherwise. Containment
    /// only: it constrains no relationship, since linking is governed by
    /// `[[edges]]` alone.
    #[serde(default)]
    pub parent_type: Option<String>,
    /// The ordered list of agent action skill names offered for this type. An
    /// absent or empty list turns agent mode off for the type.
    #[serde(default)]
    pub agents: Vec<String>,
    /// A short statement of what documents of this type are for, surfaced to
    /// authors and agents as authoring guidance.
    #[serde(default)]
    pub intent: Option<String>,
    /// The authorship ceiling for this type -- how much of a document's body an
    /// AI may write: `human`, `assisted` (default), or `generated`.
    #[serde(default)]
    pub authorship: Authorship,
    /// What drives this type's staleness band: `age` (default), banding by the
    /// `[staleness]` thresholds, or `drift`, going stale on any change under a
    /// document's `governs` globs since its review anchor.
    #[serde(default)]
    pub staleness: StalenessDriver,
    /// The valid statuses (`states`) and permitted transitions (`edges`) for
    /// this type. `update --status` is gated by these edges; a lifecycle with
    /// states but no edges is unconstrained.
    #[serde(default)]
    pub lifecycle: Lifecycle,
    /// Declared custom frontmatter attributes for this type, each with a name,
    /// kind, requiredness, and (for `enum` kinds) permitted values.
    #[serde(default)]
    pub attributes: Vec<AttrDef>,
    /// Overrides the default `lazyspec:{name}` GitHub label used to identify
    /// this type's issues, for `github-issues`-backed types. Unused by other
    /// stores.
    #[serde(default, rename = "github_label")]
    pub label_override: Option<String>,
    /// A GitHub label naming this type as a classification signal, distinct
    /// from `label_override`'s identity label. Drives discovery/matching and,
    /// when set, replaces the `lazyspec:{name}` identity label as the sole
    /// label attached on create (see `github_create_labels`).
    #[serde(default)]
    pub github_issue_tag: Option<String>,
    /// A GitHub native issue type naming this type as a classification signal.
    /// Drives discovery and classification, and is pushed on create; when set,
    /// it replaces the `lazyspec:{name}` identity label (see
    /// `github_create_labels`).
    #[serde(default)]
    pub github_issue_type: Option<String>,
    /// The id of a `github-projects`-backed document (e.g. `PROJECT-7`) whose
    /// board's `Status` single-select field is the authority for this type's
    /// lifecycle. That field's options become the type's `lifecycle` states,
    /// persisted at fetch, and each document's status is its own `Status` cell on
    /// that board -- so fetch adds a document of the type that is not yet an item
    /// of the board to it, leaving the new item's cell empty. Only the nominated
    /// board is authoritative: any other board a document belongs to still
    /// contributes plain `PROJECT-n.<field>` attributes and does not affect
    /// lifecycle. Unused by other stores.
    #[serde(default)]
    pub status_authority: Option<String>,
    /// The ClickUp List id this type binds to, for `clickup-tasks`-backed types.
    /// Each such type materializes exactly one bound List's tasks. Unused by
    /// other stores.
    #[serde(default)]
    pub clickup_list_id: Option<String>,
    /// The ClickUp custom task type (`custom_item_id`) stamped on this type's
    /// tasks, for `clickup-tasks`-backed types. A numeric id only -- name->id
    /// resolution is deferred. Setting it on any other store is a config error.
    /// Unused by other stores.
    #[serde(default)]
    pub clickup_task_type: Option<i64>,
    /// Maps a lazyspec name to the ClickUp custom-field uuid that holds it, for
    /// anything with no native ClickUp field (RFC-056 §Field mapping). The
    /// reserved key [`CLICKUP_RELATIONS_FIELD`] names the *text* field carrying
    /// the serialized relations block; every other key names a non-native
    /// attribute. Read via [`TypeDef::clickup_field_id`] (name -> uuid, the write
    /// direction) and [`TypeDef::clickup_field_name`] (uuid -> name, the decode
    /// direction). Unused by other stores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clickup_custom_field_map: Option<HashMap<String, String>>,
}

/// The reserved [`TypeDef::clickup_custom_field_map`] key naming the ClickUp
/// *text* custom field that holds a task's serialized lazyspec relations block
/// (the `issue_body.rs` YAML `- implements: RFC-056` shape). Relations round-trip
/// through one text field, not a relationship-type field (RFC-056 §Relations), so
/// one reserved key names it; any other map key names a non-native attribute.
pub const CLICKUP_RELATIONS_FIELD: &str = "relations";

/// One entry in the `[[relationships]]` block: a relationship name and its
/// optional inverse keyword. A relationship with no `inverse` is symmetric
/// (e.g. `related-to`); a directional one declares its inverse (e.g.
/// `implements` / `implemented-by`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct RelationshipDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inverse: Option<String>,
    /// Names a GitHub-native edge this relationship maps onto (e.g.
    /// `"milestone"`, `"sub-issue"`, `"membership"`), so linking writes the
    /// native association instead of (or alongside) the frontmatter relation.
    /// Absent for ordinary relationships.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_native: Option<String>,
    /// This relationship's blanket traversal role, holding for every pair of
    /// types it links. The walks read it only where no `[[edges]]` row assigns
    /// this relationship a role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traversal: Option<Traversal>,
}

/// The canonical starter relationship vocabulary, mirroring the closed enum that
/// preceded the config registry. Used by `init`'s `starter_config`, the
/// `to_toml` writer, and the test-only `Config::default()`. The load path
/// carries none (ADR-011): a real config must declare `[[relationships]]`.
///
/// None of them carries a `traversal` marker. The walks these relationships used
/// to declare are declared by [`starter_edges`]'s two blanket rows instead, and
/// a row assigning a relationship a role suppresses that relationship's marker
/// anyway (ADR-035) -- so keeping the markers would change no behaviour and
/// would teach every new project to state its DAG in two tables, which is the
/// defect the edge table exists to end (RFC-067 §Problem).
pub fn starter_relationships() -> Vec<RelationshipDef> {
    let directional = |name: &str, inverse: &str| RelationshipDef {
        name: name.to_string(),
        inverse: Some(inverse.to_string()),
        github_native: None,
        traversal: None,
    };
    vec![
        directional("implements", "implemented-by"),
        directional("supersedes", "superseded-by"),
        directional("blocks", "blocked-by"),
        RelationshipDef {
            name: "related-to".to_string(),
            inverse: None,
            github_native: None,
            traversal: None,
        },
    ]
}

pub(crate) fn default_lifecycle() -> Lifecycle {
    let edge = |from: &str, to: &str| Edge {
        from: from.into(),
        to: to.into(),
    };
    Lifecycle {
        states: [
            "draft",
            "review",
            "accepted",
            "in-progress",
            "complete",
            "rejected",
            "superseded",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
        edges: vec![
            edge("draft", "review"),
            edge("review", "accepted"),
            edge("review", "rejected"),
            edge("accepted", "in-progress"),
            edge("in-progress", "complete"),
            edge("*", "superseded"),
        ],
    }
}

/// True iff `status` names one of `type_def`'s declared lifecycle states.
pub fn validate_status(type_def: &TypeDef, status: &Status) -> Result<()> {
    if type_def.accepts_status(status) {
        return Ok(());
    }
    bail!(
        "status \"{}\" is not a valid state for type \"{}\" (allowed: {})",
        status,
        type_def.name,
        type_def.effective_lifecycle().states.join(", ")
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentConfig {
    // Serialized so `init` writes `[[types]]` into the config it scaffolds, but
    // deserialized via `RawConfig` in `Config::parse`, not the derive.
    #[serde(skip_deserializing)]
    pub types: Vec<TypeDef>,
    pub naming: Naming,
    #[serde(skip)]
    pub sqids: Option<SqidsConfig>,
    #[serde(skip)]
    pub reserved: Option<ReservedConfig>,
    #[serde(skip)]
    pub github: Option<GithubConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilesystemConfig {
    pub templates: Templates,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
pub struct StatusBarConfig {
    #[serde(default = "default_statusbar_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub left: Option<Vec<String>>,
    #[serde(default)]
    pub center: Option<Vec<String>>,
    #[serde(default)]
    pub right: Option<Vec<String>>,
}

fn default_statusbar_enabled() -> bool {
    true
}

impl Default for StatusBarConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            left: None,
            center: None,
            right: None,
        }
    }
}

fn default_multiline_max_expanded_height() -> usize {
    5
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MultiLineConfig {
    #[serde(default = "default_multiline_max_expanded_height")]
    pub max_expanded_height: usize,
}

impl Default for MultiLineConfig {
    fn default() -> Self {
        Self {
            max_expanded_height: default_multiline_max_expanded_height(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct UiConfig {
    #[serde(default)]
    pub ascii_diagrams: bool,
    #[serde(default)]
    pub statusbar: StatusBarConfig,
    #[serde(default)]
    pub multiline: MultiLineConfig,
    #[serde(default)]
    pub graph: GraphConfig,
    /// The `[tui.table]` block: the doc-table columns for the types view. Column
    /// ids are the built-ins `status` / `tags` / `provenance` / `related` plus any
    /// declared attribute name. Carries a serde default so a config without the
    /// block still loads with today's visual column set.
    #[serde(default)]
    pub table: TableConfig,
    /// The `[tui.status_colors]` table: per-status colour overrides mapping a
    /// status name to a raw colour string (named ANSI colour or `#rrggbb` hex).
    /// Parsing into a concrete colour happens TUI-side, not in the engine.
    #[serde(default)]
    pub status_colors: BTreeMap<String, String>,
    /// The `[tui] viewer` command spawned by `show --open` (and the TUI open
    /// keybind) to view a document that has no web URL -- git-ref/clickup docs
    /// and filesystem docs whose repo coords don't resolve. Absent -> opening
    /// such a document errors rather than guessing a viewer.
    #[serde(default)]
    pub viewer: Option<String>,
}

fn default_graph_columns() -> Vec<String> {
    vec!["status".to_string(), "related".to_string()]
}

fn default_graph_sort() -> String {
    "path".to_string()
}

/// The `[tui.graph]` block: the nested-table columns and the default sibling
/// sort column. Column ids are the built-ins `status` / `related` plus any
/// declared attribute name; `sort` is `path` (the topo tiebreak) or any column
/// id. Both carry serde defaults so a config without the block still loads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct GraphConfig {
    #[serde(default = "default_graph_columns")]
    pub columns: Vec<String>,
    #[serde(default = "default_graph_sort")]
    pub sort: String,
}

impl Default for GraphConfig {
    fn default() -> Self {
        GraphConfig {
            columns: default_graph_columns(),
            sort: default_graph_sort(),
        }
    }
}

pub fn default_table_columns() -> Vec<String> {
    vec![
        "status".to_string(),
        "tags".to_string(),
        "assignee".to_string(),
        "provenance".to_string(),
    ]
}

/// The `[tui.table]` block: the doc-table columns for the types view. Column ids
/// are the built-ins `status` / `tags` / `provenance` / `related` plus any
/// declared attribute name. Carries a serde default so a config without the block
/// still loads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct TableConfig {
    #[serde(default = "default_table_columns")]
    pub columns: Vec<String>,
}

impl Default for TableConfig {
    fn default() -> Self {
        TableConfig {
            columns: default_table_columns(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(flatten)]
    pub documents: DocumentConfig,
    #[serde(flatten)]
    pub filesystem: FilesystemConfig,
    // Serialized so `to_toml` writes `[[relationships]]` into the config it emits,
    // but deserialized via `RawConfig` in `Config::parse`, not the derive.
    #[serde(skip_deserializing)]
    pub relationships: Vec<RelationshipDef>,
    #[serde(rename = "tui")]
    pub ui: UiConfig,
    // Serialized so `to_toml` writes `[[edges]]` into the config it emits, but
    // deserialized via `RawConfig` in `Config::parse`, not the derive. An empty
    // set is skipped: a bare `edges = []` key would be hoisted above the tables
    // and collide with any `[[edges]]` header the user later appends.
    #[serde(skip_deserializing, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<EdgeDef>,
    #[serde(skip)]
    pub ref_count_ceiling: usize,
    #[serde(default)]
    pub certification: CertificationConfig,
    #[serde(default)]
    pub agents: AgentsConfig,
    #[serde(default)]
    pub skills: SkillsConfig,
    /// The optional `[web]` repo-coordinate overrides (RFC-052). `None` when the
    /// table is absent.
    #[serde(skip)]
    pub web: Option<WebConfig>,
    /// The `[git-ref]` table: the remote the git-ref store fetches from (and,
    /// later, pushes to). Defaults to `origin`. Serialized into `config --json`
    /// but parsed via `RawConfig`.
    #[serde(rename = "git-ref", default, skip_deserializing)]
    pub git_ref: GitRefConfig,
    /// The `[governs]` table: which files must be owned by a document, how
    /// loudly to report the ones that are not, and the code root globs resolve
    /// against. Serialized into `config --json` but parsed via `RawConfig`.
    #[serde(default, skip_deserializing)]
    pub governs: GovernsConfig,
    /// The `[staleness]` table: the age thresholds the `fresh`/`aging`/`stale`
    /// bands step at. Serialized into `config --json` but parsed via `RawConfig`.
    #[serde(default, skip_deserializing)]
    pub staleness: StalenessConfig,
    /// The `[[hooks]]` table (RFC-075): external commands bound to lazyspec
    /// events. Serialized into `config --json` but parsed via `RawConfig`.
    #[serde(default, skip_deserializing, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HookDef>,
    /// The extended location this config resolved from, when its
    /// `.lazyspec.toml` declared only `extends` (STORY-284). `None` for a
    /// config that declares its own `[[types]]`. Skipped on both directions:
    /// `to_toml` never writes it (it is derived, not declared) and `config
    /// --json` reports it separately so it is never double-reported.
    #[serde(skip)]
    pub extends: Option<Extends>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Templates {
    pub dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Naming {
    pub pattern: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CertificationConfig {
    #[serde(default = "default_normalize")]
    pub normalize: bool,
    #[serde(default)]
    pub overrides: HashMap<String, CertificationOverride>,
}

impl Default for CertificationConfig {
    fn default() -> Self {
        CertificationConfig {
            normalize: default_normalize(),
            overrides: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CertificationOverride {
    pub normalize: bool,
}

pub fn default_normalize() -> bool {
    true
}

impl CertificationConfig {
    pub fn should_normalize(&self, spec_path: &str) -> bool {
        if let Some(override_cfg) = self.overrides.get(spec_path) {
            return override_cfg.normalize;
        }
        self.normalize
    }
}

#[derive(Deserialize, JsonSchema)]
struct RawNumbering {
    sqids: Option<SqidsConfig>,
    reserved: Option<ReservedConfig>,
}

fn default_cache_ttl() -> u64 {
    60
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
pub struct GithubConfig {
    pub repo: Option<String>,
    #[serde(default = "default_cache_ttl")]
    pub cache_ttl: u64,
}

/// The optional `[web]` table (RFC-052): overrides for the GitHub repo
/// coordinates the read-only web view deep-links against. Each field overrides
/// the value otherwise inferred from the `origin` remote (owner/repo) or the
/// current branch. All optional and independently overriding -- absence of the
/// whole table is fine and falls back to `origin`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default, JsonSchema)]
pub struct WebConfig {
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
}

/// The `[git-ref]` table: settings for the `git-ref` document store. `remote`
/// names the git remote that git-ref fetch (and, later, push) targets and is the
/// single source of truth for it (STORY-218 AC1); it defaults to `origin`.
/// Absence of the whole table falls back to that default.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct GitRefConfig {
    #[serde(default = "default_git_ref_remote")]
    pub remote: String,
}

pub fn default_git_ref_remote() -> String {
    "origin".to_string()
}

impl Default for GitRefConfig {
    fn default() -> Self {
        GitRefConfig {
            remote: default_git_ref_remote(),
        }
    }
}

/// The `[governs]` table (RFC-068). `scope` selects the files that must be
/// governed by some document; `unowned` is the severity for one that is not,
/// absent meaning the check is off; `root` is the code root that `governs`
/// globs resolve against, for a docs-repo split.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
pub struct GovernsConfig {
    #[serde(default)]
    pub scope: Vec<String>,
    #[serde(default)]
    pub unowned: Option<Severity>,
    #[serde(default = "default_governs_root")]
    #[schemars(with = "String")]
    pub root: std::path::PathBuf,
}

pub fn default_governs_root() -> std::path::PathBuf {
    std::path::PathBuf::from(".")
}

impl Default for GovernsConfig {
    fn default() -> Self {
        GovernsConfig {
            scope: Vec::new(),
            unowned: None,
            root: default_governs_root(),
        }
    }
}

/// A whole number of days, spelled `"90d"`. The staleness bands compare nothing
/// finer than a day, so that is all this parses and all it yields; it renders
/// back to `"90d"` so a config round-trips through `to_toml`.
/// `PartialOrd` is load-bearing: `Config::load` rejects an `aging` past `stale`
/// by comparing the two directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "String", into = "String")]
#[schemars(with = "String")]
pub struct Days(pub u64);

impl TryFrom<String> for Days {
    type Error = String;

    fn try_from(s: String) -> std::result::Result<Self, Self::Error> {
        s.strip_suffix('d')
            .and_then(|n| n.parse().ok())
            .map(Days)
            .ok_or_else(|| format!("expected a day count like \"90d\", got \"{s}\""))
    }
}

impl From<Days> for String {
    fn from(d: Days) -> String {
        format!("{}d", d.0)
    }
}

/// The `[staleness]` table (RFC-069): the day thresholds an `age`-driven band
/// steps at. A document younger than `aging` is fresh, one at or past `stale` is
/// stale, and anything between is aging.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct StalenessConfig {
    #[serde(default = "default_aging")]
    pub aging: Days,
    #[serde(default = "default_stale")]
    pub stale: Days,
    #[serde(default)]
    pub finding: StalenessFinding,
}

/// The lazyspec event a `[[hooks]]` entry is bound to (RFC-075). The event is
/// the whole contract: what the hook receives, what it may return, and whether
/// an error finding blocks anything.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HookEvent {
    Validate,
    PreTransition,
}

impl HookEvent {
    pub fn as_str(&self) -> &'static str {
        match self {
            HookEvent::Validate => "validate",
            HookEvent::PreTransition => "pre-transition",
        }
    }
}

impl std::fmt::Display for HookEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

pub const DEFAULT_HOOK_TIMEOUT_SECS: u64 = 30;

/// One `[[hooks]]` entry (RFC-075): an external command lazyspec feeds
/// documents as JSON on stdin and reads findings (and, on `pre-transition`,
/// body updates) back from on stdout.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HookDef {
    /// Names the hook in findings, `hook list`, and the validate cache.
    pub name: String,
    pub event: HookEvent,
    /// The argv to spawn, resolved from the project root. No shell.
    pub run: Vec<String>,
    /// The document types the hook fires for. Empty is every type.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    /// `pre-transition` only: the status the document is leaving.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// `pre-transition` only: the status the document is moving to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// Other types whose documents the hook reads, sent as `context`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_types: Vec<String>,
    /// Seconds before the hook is killed. Defaults to 30.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
}

impl HookDef {
    pub fn timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.timeout.unwrap_or(DEFAULT_HOOK_TIMEOUT_SECS))
    }

    pub fn applies_to_type(&self, type_name: &str) -> bool {
        self.types.is_empty() || self.types.iter().any(|t| t == type_name)
    }

    pub fn applies_to_transition(&self, from: &str, to: &str) -> bool {
        self.from.as_deref().is_none_or(|f| f == from) && self.to.as_deref().is_none_or(|t| t == to)
    }
}

fn check_hooks(hooks: &[HookDef], types: &[TypeDef]) -> Result<()> {
    let mut seen = HashSet::new();
    for hook in hooks {
        if !seen.insert(hook.name.as_str()) {
            bail!(
                "hook \"{}\" is declared more than once; hook names must be unique",
                hook.name
            );
        }
        if hook.run.first().is_none_or(|program| program.is_empty()) {
            bail!("hook \"{}\" has an empty `run`; name the program to spawn, e.g. run = [\".lazyspec/hooks/{}\"]", hook.name, hook.name);
        }
        if hook.event == HookEvent::Validate && (hook.from.is_some() || hook.to.is_some()) {
            bail!("hook \"{}\" sets `from`/`to` on event = \"validate\"; they only apply to event = \"pre-transition\"", hook.name);
        }
        if hook.timeout == Some(0) {
            bail!(
                "hook \"{}\" sets timeout = 0; give it at least one second",
                hook.name
            );
        }
        for type_name in hook.types.iter().chain(&hook.context_types) {
            if !types.iter().any(|t| &t.name == type_name) {
                bail!(
                    "hook \"{}\" names unknown type \"{}\" (not declared in [[types]])",
                    hook.name,
                    type_name
                );
            }
        }
    }
    Ok(())
}

/// Whether `validate` reports stale documents, and how loudly (RFC-069).
///
/// Three written values rather than `Option<Severity>`, because the default is
/// on: absence already means `warning`, so opting out needs a spelling of its
/// own. `[governs] unowned` can spell off as absence only because its default
/// is off. [`severity`](StalenessFinding::severity) is what the rule reads, and
/// that is the `Option<Severity>` RFC-069 §Interfaces publishes.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum StalenessFinding {
    Off,
    #[default]
    Warning,
    Error,
}

impl StalenessFinding {
    /// The severity a stale document is reported at, or `None` when the check is
    /// off -- which is a gate on computing staleness at all, not a filter over
    /// findings already computed.
    pub fn severity(&self) -> Option<Severity> {
        match self {
            StalenessFinding::Off => None,
            StalenessFinding::Warning => Some(Severity::Warning),
            StalenessFinding::Error => Some(Severity::Error),
        }
    }
}

fn default_aging() -> Days {
    Days(90)
}

fn default_stale() -> Days {
    Days(180)
}

impl Default for StalenessConfig {
    fn default() -> Self {
        StalenessConfig {
            aging: default_aging(),
            stale: default_stale(),
            finding: StalenessFinding::default(),
        }
    }
}

/// What drives a type's staleness band (RFC-069). `age` bands by the
/// `[staleness]` thresholds; `drift` goes stale on any change under the
/// document's `governs` globs since its review anchor, falling back to `age`
/// when it has nothing to diff.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum StalenessDriver {
    #[default]
    Age,
    Drift,
}

impl std::fmt::Display for StalenessDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            StalenessDriver::Age => "age",
            StalenessDriver::Drift => "drift",
        })
    }
}

/// The global `[agents]` block. `interactive` is the optional `bash -lc` shell
/// command for terminal handover (e.g. `claude "$LAZYSPEC_PROMPT"`). Zero-defaults
/// (ADR-015): absent -> None -> interactive run mode is unavailable and not offered.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default, JsonSchema)]
pub struct AgentsConfig {
    #[serde(default)]
    pub interactive: Option<String>,
}

pub fn default_skills_entry() -> String {
    "lazy".to_string()
}

/// The global `[skills]` block. `entry` names the router skill that `skills
/// install` renames the embedded router directory to. Zero-defaults (ADR-015):
/// absent -> `entry = "lazy"`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
pub struct SkillsConfig {
    #[serde(default = "default_skills_entry")]
    pub entry: String,
}

impl Default for SkillsConfig {
    fn default() -> Self {
        SkillsConfig {
            entry: default_skills_entry(),
        }
    }
}

#[derive(Deserialize, JsonSchema)]
struct RawConfig {
    /// The document types this project declares, one per `[[types]]` block. At
    /// least one type is required.
    types: Option<Vec<TypeDef>>,
    /// The relationship vocabulary, one per `[[relationships]]` block. Each
    /// declares a name and optional inverse; the block is required.
    relationships: Option<Vec<RelationshipDef>>,
    // The retired `[[rules]]` table, read as opaque values and never as a
    // shape: nothing in the load path understands a rule any more, and the one
    // command that still does -- `fix --config` -- reads the source text
    // itself. The field survives its type only so a config still declaring the
    // table is refused by name rather than silently ignored (STORY-259,
    // ADR-011). It is absent from the schema for the same reason: `[[rules]]`
    // is not part of the config language the schema documents.
    #[schemars(skip)]
    rules: Option<Vec<toml::Value>>,
    /// The document DAG's edge kinds, one per `[[edges]]` block: source type,
    /// permitted target types, the relationship realizing the edge, and the
    /// severity of its absence.
    // `via` is optional on the raw shape only so its absence can be reported
    // against the edge by name; the schema documents the field as required.
    #[schemars(with = "Option<Vec<EdgeDef>>")]
    edges: Option<Vec<RawEdgeDef>>,
    /// The `[templates]` block: where Markdown document templates live.
    templates: Option<Templates>,
    /// The `[naming]` block: the filename pattern new documents are created
    /// under (e.g. `{type}-{n:03}-{title}.md`).
    naming: Option<Naming>,
    /// The `[tui]` block: terminal UI preferences (status bar, multiline
    /// rendering, graph columns, ASCII diagrams, status colours).
    tui: Option<UiConfig>,
    /// The `[numbering]` block: `sqids` and `reserved` sub-tables backing the
    /// `sqids`/`reserved` numbering strategies used by types.
    numbering: Option<RawNumbering>,
    /// The maximum number of distinct `@ref` code-reference targets a document
    /// may embed before `validate` warns that it should be split. Defaults to 15.
    #[serde(default)]
    ref_count_ceiling: Option<usize>,
    /// The `[certification]` block: whether document bodies are normalized on
    /// write, with optional per-document overrides.
    #[serde(default)]
    certification: Option<CertificationConfig>,
    /// The `[github]` block: repo coordinates and cache TTL. Required when any
    /// type uses a GitHub-backed store.
    github: Option<GithubConfig>,
    /// The `[agents]` block: the interactive agent run-mode shell command.
    #[serde(default)]
    agents: Option<AgentsConfig>,
    /// The `[skills]` block: the router skill entry name that `skills install`
    /// uses (default `lazy`).
    #[serde(default)]
    skills: Option<SkillsConfig>,
    /// The `[web]` block: overrides for the GitHub repo coordinates (owner,
    /// repo, branch) the read-only web view deep-links against.
    #[serde(default)]
    web: Option<WebConfig>,
    /// The `[git-ref]` block: the remote the git-ref store targets (default
    /// `origin`).
    #[serde(rename = "git-ref", default)]
    git_ref: Option<GitRefConfig>,
    /// The `[governs]` block: the files that must be governed, the severity of
    /// an ungoverned one, and the code root globs resolve against.
    #[serde(default)]
    governs: Option<GovernsConfig>,
    /// The `[staleness]` block: the age thresholds the staleness bands step at.
    #[serde(default)]
    staleness: Option<StalenessConfig>,
    /// External commands bound to lazyspec events, one per `[[hooks]]` block:
    /// `validate` hooks add findings, `pre-transition` hooks can block a status
    /// change or return body updates saved with it.
    #[serde(default)]
    hooks: Option<Vec<HookDef>>,
    /// `extends`: point this config at another directory's `.lazyspec.toml`
    /// instead of declaring `[[types]]`/`[[relationships]]` locally -- the
    /// whole config, since STORY-284's exclusivity rule forbids any sibling
    /// key. [`extends::probe`] reads this out of the raw TOML text before
    /// `RawConfig` deserializes, so this field is never read here; it exists
    /// only so `config schema` documents the key.
    #[allow(dead_code)]
    #[serde(default)]
    extends: Option<String>,
}

/// The JSON Schema for `.lazyspec.toml`, derived from the private `RawConfig`
/// deserialize path (the input grammar), not the assembled `Config` output
/// shape. Serves as an LLM-readable config reference and backs editor
/// autocomplete.
pub fn config_schema() -> schemars::Schema {
    schemars::schema_for!(RawConfig)
}

/// The canonical starter document types. The engine carries no built-in types in
/// its load path (see ADR-011); this is the set `init` writes into a fresh config
/// and the set the `#[cfg(test)]` `Config::default()` fixture uses.
pub fn starter_types() -> Vec<TypeDef> {
    let simple = |name: &str, plural: &str, dir: &str, prefix: &str, icon: &str| TypeDef {
        name: name.to_string(),
        plural: plural.to_string(),
        dir: dir.to_string(),
        prefix: prefix.to_string(),
        icon: Some(icon.to_string()),
        numbering: NumberingStrategy::default(),
        subdirectory: false,
        store: StoreBackend::default(),
        singleton: false,
        parent_type: None,
        agents: Vec::new(),
        intent: None,
        authorship: Authorship::default(),
        lifecycle: default_lifecycle(),
        attributes: Vec::new(),
        label_override: None,
        github_issue_tag: None,
        github_issue_type: None,
        staleness: StalenessDriver::default(),
        status_authority: None,
        clickup_list_id: None,
        clickup_task_type: None,
        clickup_custom_field_map: None,
        remote: None,
        branch: None,
    };
    vec![
        simple("rfc", "rfcs", "docs/rfcs", "RFC", "●"),
        simple("story", "stories", "docs/stories", "STORY", "▲"),
        simple(
            "iteration",
            "iterations",
            "docs/iterations",
            "ITERATION",
            "◆",
        ),
        simple("adr", "adrs", "docs/adrs", "ADR", "■"),
        simple("spec", "specs", "docs/specs", "SPEC", "📋"),
        TypeDef {
            name: "convention".to_string(),
            plural: "convention".to_string(),
            dir: "docs/convention".to_string(),
            prefix: "CONVENTION".to_string(),
            icon: Some("📜".to_string()),
            numbering: NumberingStrategy::default(),
            subdirectory: true,
            store: StoreBackend::default(),
            singleton: true,
            parent_type: None,
            agents: Vec::new(),
            intent: None,
            authorship: Authorship::default(),
            lifecycle: default_lifecycle(),
            attributes: Vec::new(),
            label_override: None,
            github_issue_tag: None,
            github_issue_type: None,
            staleness: StalenessDriver::default(),
            status_authority: None,
            clickup_list_id: None,
            clickup_task_type: None,
            clickup_custom_field_map: None,
            remote: None,
            branch: None,
        },
        TypeDef {
            name: "dictum".to_string(),
            plural: "dicta".to_string(),
            dir: "docs/convention".to_string(),
            prefix: "DICTUM".to_string(),
            icon: Some("⚖".to_string()),
            numbering: NumberingStrategy::default(),
            subdirectory: false,
            store: StoreBackend::default(),
            singleton: false,
            parent_type: Some("convention".to_string()),
            agents: Vec::new(),
            intent: None,
            authorship: Authorship::default(),
            lifecycle: default_lifecycle(),
            attributes: Vec::new(),
            label_override: None,
            github_issue_tag: None,
            github_issue_type: None,
            staleness: StalenessDriver::default(),
            status_authority: None,
            clickup_list_id: None,
            clickup_task_type: None,
            clickup_custom_field_map: None,
            remote: None,
            branch: None,
        },
    ]
}

/// The starter DAG stated as `[[edges]]` rows: what `init` writes into a fresh
/// project (ADR-011 keeps the load path free of all of it), and what
/// `fix --config` seeds into a config that has declared no DAG of its own.
/// Three constraints and the two walks they hang on, which is the shape this
/// repository's own migrated config carries.
///
/// The two chain constraints name `implements` rather than wildcarding `via`,
/// because a wildcard would scaffold exactly the imprecision the edge table
/// exists to escape.
///
/// The two blanket rows are what make the set a hierarchy and a neighbourhood
/// rather than three demands for a link: `implements` chain and `related-to`
/// related, between any pair of types, exactly as the relationships' global
/// `traversal` markers once did. They wildcard both type positions on purpose
/// (RFC-067 §"The traversal cost, stated plainly"): a scaffold that named pairs
/// would emit a row per type pair, and the precision the table makes available
/// is the project's to spend, not the scaffold's. They also suppress those
/// markers (ADR-035), which is why they must be here and not left implicit: the
/// concrete rows alone would suppress them too and narrow the chain to the two
/// pairs they name. The concrete rows carry the chain role as well, because a
/// wildcard `from` enumerates no child types
/// ([`TraversalWalk::child_types_for`]) and the prompt context's child-type
/// listing has nothing else to read.
///
/// `adrs-need-relations` demands a relationship without naming one, which is
/// `to = "*"`, `via = "*"` -- the shape RFC-067 §Design gives a
/// `relation-existence` rule. The wildcards here are the intended ones, and it
/// states no traversal: a wildcard `via` row that did would suppress every
/// declared relationship's marker at once (ADR-035 §Consequences).
///
/// [`TraversalWalk::child_types_for`]: crate::engine::traversal::TraversalWalk
pub fn starter_edges() -> Vec<EdgeDef> {
    let implements = || RelSelector::Named(vec!["implements".to_string()]);
    let one = |name: &str| TypeSelector::Types(vec![name.to_string()]);
    vec![
        EdgeDef {
            name: "stories-need-rfcs".to_string(),
            from: one("story"),
            to: one("rfc"),
            via: implements(),
            required: Some(Severity::Warning),
            traversal: Some(Traversal::Chain),
        },
        EdgeDef {
            name: "iterations-need-stories".to_string(),
            from: one("iteration"),
            to: one("story"),
            via: implements(),
            required: Some(Severity::Error),
            traversal: Some(Traversal::Chain),
        },
        EdgeDef {
            name: "adrs-need-relations".to_string(),
            from: one("adr"),
            to: TypeSelector::Any,
            via: RelSelector::Any,
            required: Some(Severity::Error),
            traversal: None,
        },
        EdgeDef {
            name: "implements-traversal".to_string(),
            from: TypeSelector::Any,
            to: TypeSelector::Any,
            via: implements(),
            required: None,
            traversal: Some(Traversal::Chain),
        },
        EdgeDef {
            name: "related-to-traversal".to_string(),
            from: TypeSelector::Any,
            to: TypeSelector::Any,
            via: RelSelector::Named(vec!["related-to".to_string()]),
            required: None,
            traversal: Some(Traversal::Related),
        },
    ]
}

/// The starter vocabulary with the ADR-035 traversal markers put back on it.
/// This is not what `init` scaffolds -- a scaffolded project states its walks as
/// [`starter_edges`] rows, which is why [`starter_relationships`] itself marks
/// nothing. It is the marker fallback: the legacy spelling the loader still
/// honours where no row assigns a relationship a role, which is the only thing
/// [`Config::default`]'s edge-less fixture can walk on.
#[cfg(any(test, feature = "test-support"))]
fn legacy_marked_relationships() -> Vec<RelationshipDef> {
    starter_relationships()
        .into_iter()
        .map(|rel| {
            let traversal = match rel.name.as_str() {
                "implements" => Some(Traversal::Chain),
                "related-to" => Some(Traversal::Related),
                _ => None,
            };
            RelationshipDef { traversal, ..rel }
        })
        .collect()
}

#[cfg(any(test, feature = "test-support"))]
impl Default for Config {
    fn default() -> Self {
        Config {
            documents: DocumentConfig {
                types: starter_types(),
                naming: Naming {
                    pattern: "{type}-{n:03}-{title}.md".to_string(),
                },
                sqids: None,
                reserved: None,
                github: None,
            },
            filesystem: FilesystemConfig {
                templates: Templates {
                    dir: ".lazyspec/templates".to_string(),
                },
            },
            relationships: legacy_marked_relationships(),
            ui: UiConfig::default(),
            edges: Vec::new(),
            ref_count_ceiling: 15,
            certification: CertificationConfig::default(),
            agents: AgentsConfig::default(),
            skills: SkillsConfig::default(),
            web: None,
            git_ref: GitRefConfig::default(),
            governs: GovernsConfig::default(),
            staleness: StalenessConfig::default(),
            hooks: Vec::new(),
            extends: None,
        }
    }
}

impl DocumentConfig {
    pub fn github_issues_types(&self) -> Vec<&str> {
        self.types
            .iter()
            .filter(|t| t.store == StoreBackend::GithubIssues)
            .map(|t| t.name.as_str())
            .collect()
    }

    pub fn has_github_issues_types(&self) -> bool {
        self.types
            .iter()
            .any(|t| t.store == StoreBackend::GithubIssues)
    }
}

// A TOML-level failure aborts before serde (and thus before any of parse_inner's
// own diagnostics) can run, so the raw message is all the user gets. The one
// shape worth enriching is a duplicate `attributes` key on a type -- an inline
// `attributes = []` colliding with `[[types.attributes]]` blocks (the hand-edit
// that broke this very repo's config, AUDIT-018 F1). TOML rejects it at the
// grammar level, so the type is named here by scanning the source above the
// error span; the original error (with its line/column snippet) is kept below
// the hint. Anything else passes through untouched.
fn enrich_parse_error(toml_str: &str, err: toml::de::Error) -> anyhow::Error {
    let span = err.span().unwrap_or_default();
    if err.message() != "duplicate key" || toml_str.get(span.clone()) != Some("attributes") {
        return err.into();
    }
    let offset = span.start;
    let Some(name) = enclosing_type_name(toml_str, offset) else {
        return err.into();
    };
    anyhow::anyhow!(
        "type \"{name}\" in .lazyspec.toml declares `attributes` twice: an inline \
         `attributes = []` key and [[types.attributes]] blocks. Delete the inline \
         `attributes = [...]` line and keep the [[types.attributes]] blocks.\n\n{err}"
    )
}

// The `name` of the [[types]] block enclosing byte `offset`, per the source
// text alone (the document is unparseable at this point). Sub-table headers
// like [[types.attributes]] stay inside the block; any other header ends it.
fn enclosing_type_name(toml_str: &str, offset: usize) -> Option<String> {
    let head = &toml_str[..offset.min(toml_str.len())];
    let mut name = None;
    let mut in_type = false;
    for line in head.lines() {
        let line = line.trim();
        if line.starts_with("[[types]]") {
            in_type = true;
            name = None;
        } else if line.starts_with('[') && !line.starts_with("[[types.") {
            in_type = false;
            name = None;
        } else if in_type && name.is_none() {
            if let Some(value) = line
                .strip_prefix("name")
                .map(str::trim_start)
                .and_then(|rest| rest.strip_prefix('='))
            {
                name = Some(value.trim().trim_matches('"').to_string());
            }
        }
    }
    name
}

impl Config {
    pub fn parse(toml_str: &str) -> Result<Self> {
        Self::parse_inner(toml_str, false)
    }

    /// Lenient parse used only by `fix --config`: tolerates a missing
    /// `[[relationships]]` block (treating it as empty) so the migration can
    /// read an upgraded legacy config that strict load would reject. All other
    /// validation (types, numbering, github, etc.) is preserved.
    pub fn parse_lenient(toml_str: &str) -> Result<Self> {
        Self::parse_inner(toml_str, true)
    }

    fn parse_inner(toml_str: &str, lenient: bool) -> Result<Self> {
        if extends::probe(toml_str)?.is_some() {
            bail!(
                "this project extends another project's config via `extends`; edit \
                 types, relationships, and edges at the extended location, not here"
            );
        }

        let raw: RawConfig =
            toml::from_str(toml_str).map_err(|e| enrich_parse_error(toml_str, e))?;

        let types = match raw.types {
            Some(types) if !types.is_empty() => types,
            _ => bail!(
                ".lazyspec.toml is missing required [[types]]. Run `lazyspec init` to scaffold a config."
            ),
        };

        let relationships = match raw.relationships {
            Some(relationships) => relationships,
            None if lenient => Vec::new(),
            None => bail!(
                "[[relationships]] section is required; run `lazyspec fix --config` to add the standard set"
            ),
        };

        let sub_issue_rels: Vec<&str> = relationships
            .iter()
            .filter(|r| r.github_native.as_deref() == Some("sub-issue"))
            .map(|r| r.name.as_str())
            .collect();
        if sub_issue_rels.len() > 1 {
            bail!(
                "at most one relationship may declare github_native = \"sub-issue\" \
                 (GitHub sub-issues are single-parent); found {}",
                sub_issue_rels.join(", ")
            );
        }

        // RFC-067: the DAG is declared in `[[edges]]` and nowhere else, so a
        // config still declaring it as `[[rules]]` declares it twice. ADR-011:
        // a hard error naming the remedy, no silent fallback to one of the two
        // declarations. `parse_lenient` -- the read `fix --config` itself
        // depends on (ADR-012) -- goes on parsing them, or the remedy this
        // names could not read the config it repairs.
        //
        // Non-empty, because `rules = []` declares nothing and there is nothing
        // in it for the remedy to translate: refusing it would name a fix that
        // makes no change.
        if !lenient && raw.rules.is_some_and(|rules| !rules.is_empty()) {
            bail!(
                "[[rules]] is retired: the document DAG is declared in [[edges]]. Run \
                 `lazyspec fix --config --dry-run` to see what migrating this config \
                 destroys, then `lazyspec fix --config` to migrate it"
            );
        }

        let edges = raw
            .edges
            .unwrap_or_default()
            .into_iter()
            .map(|edge| {
                let via = edge.via.with_context(|| {
                    format!(
                        "edge \"{}\" declares no `via`; name the relationship that realizes it, or `via = \"*\"` for any relationship",
                        edge.name
                    )
                })?;
                Ok(EdgeDef {
                    name: edge.name,
                    from: edge.from,
                    to: edge.to,
                    via,
                    required: edge.required,
                    traversal: edge.traversal,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        for edge in &edges {
            for (position, selector) in [("from", &edge.from), ("to", &edge.to)] {
                for type_name in selector.names() {
                    // A list is a set of type names, so `"*"` inside one is a
                    // wildcard written where only a name is read. Reporting it
                    // as an undeclared type sends the reader to `[[types]]` to
                    // declare something they never meant to name.
                    if type_name == WILDCARD {
                        bail!(
                            "edge \"{}\" writes the wildcard inside a list on `{}`; a wildcard is a \
                             bare string, not a member of a set: write `{} = \"*\"`",
                            edge.name,
                            position,
                            position
                        );
                    }
                    if !types.iter().any(|t| &t.name == type_name) {
                        bail!(
                            "edge \"{}\" names unknown type \"{}\" (not declared in [[types]])",
                            edge.name,
                            type_name
                        );
                    }
                }
            }
            for via in edge.via.names() {
                // As on a type position, a list is a set of names, so a wildcard
                // written inside one would be reported as a relationship the
                // reader never meant to name.
                if via == WILDCARD {
                    bail!(
                        "edge \"{}\" writes the wildcard inside a list on `via`; a wildcard is a \
                         bare string, not a member of a set: write `via = \"*\"`",
                        edge.name
                    );
                }
                if !relationships.iter().any(|r| &r.name == via) {
                    bail!(
                        "edge \"{}\" names unknown relationship \"{}\" (not declared in [[relationships]])",
                        edge.name,
                        via
                    );
                }
            }
            // ADR-031: requiring an edge from `*` would demand it of every
            // declared type, including those where it is nonsense.
            if edge.required.is_some() && edge.from == TypeSelector::Any {
                bail!(
                    "edge \"{}\" sets `required` on a wildcard `from`, which would demand the edge from \
                     every declared type; name the source types that must carry it, or drop `required`",
                    edge.name
                );
            }
        }
        reject_edge_name_collisions(&edges)?;
        reject_requiredness_ties(&edges)?;
        reject_traversal_disagreements(&edges)?;

        let any_sqids = types
            .iter()
            .any(|t| t.numbering == NumberingStrategy::Sqids);
        let (sqids, reserved) = match raw.numbering {
            Some(n) => (n.sqids, n.reserved),
            None => (None, None),
        };

        if any_sqids {
            let Some(ref sqids_cfg) = sqids else {
                bail!("numbering = \"sqids\" requires a [numbering.sqids] section with a non-empty salt");
            };
            if sqids_cfg.salt.is_empty() {
                bail!("numbering.sqids.salt must not be empty");
            }
            if sqids_cfg.min_length < 1 || sqids_cfg.min_length > 10 {
                bail!(
                    "numbering.sqids.min_length must be between 1 and 10, got {}",
                    sqids_cfg.min_length
                );
            }
        }

        let any_reserved = types
            .iter()
            .any(|t| t.numbering == NumberingStrategy::Reserved);
        if any_reserved {
            let Some(ref reserved_cfg) = reserved else {
                bail!("numbering = \"reserved\" requires a [numbering.reserved] section");
            };
            if reserved_cfg.remote.is_empty() {
                bail!("numbering.reserved.remote must not be empty");
            }
            if reserved_cfg.format == ReservedFormat::Sqids {
                let Some(ref sqids_cfg) = sqids else {
                    bail!("numbering.reserved.format = \"sqids\" requires a [numbering.sqids] section with a non-empty salt");
                };
                if sqids_cfg.salt.is_empty() {
                    bail!("numbering.reserved.format = \"sqids\" requires a non-empty numbering.sqids.salt");
                }
                if sqids_cfg.min_length < 1 || sqids_cfg.min_length > 10 {
                    bail!(
                        "numbering.sqids.min_length must be between 1 and 10, got {}",
                        sqids_cfg.min_length
                    );
                }
            }
        }

        let any_github = types.iter().any(|t| {
            matches!(
                t.store,
                StoreBackend::GithubIssues
                    | StoreBackend::GithubMilestones
                    | StoreBackend::GithubProjects
            )
        });
        if any_github && raw.github.is_none() {
            bail!("store = \"github-issues\", \"github-milestones\", or \"github-projects\" requires a [github] section");
        }

        if let Some(t) = types
            .iter()
            .find(|t| t.clickup_task_type.is_some() && t.store != StoreBackend::ClickupTasks)
        {
            bail!(
                "type \"{}\" sets clickup_task_type but store = \"{}\"; clickup_task_type is only valid on store = \"clickup-tasks\"",
                t.name,
                t.store
            );
        }

        for t in &types {
            let is_git = t.store == StoreBackend::Git;
            if is_git && t.remote.is_none() {
                bail!(
                    "type \"{}\" sets store = \"git\" without remote; store = \"git\" requires remote = \"<clone url>\"",
                    t.name
                );
            }
            if !is_git && (t.remote.is_some() || t.branch.is_some()) {
                bail!(
                    "type \"{}\" sets remote/branch but store = \"{}\"; remote and branch are only valid on store = \"git\"",
                    t.name,
                    t.store
                );
            }
            if is_git && std::path::Path::new(&t.dir).is_absolute() {
                bail!(
                    "type \"{}\" sets store = \"git\" with absolute dir \"{}\"; a git type's dir is relative to the clone root",
                    t.name,
                    t.dir
                );
            }
        }

        let hooks = raw.hooks.unwrap_or_default();
        check_hooks(&hooks, &types)?;

        let ref_count_ceiling = raw.ref_count_ceiling.unwrap_or(15);

        let staleness = raw.staleness.unwrap_or_default();
        if staleness.aging > staleness.stale {
            bail!(
                "staleness.aging (\"{}d\") must not exceed staleness.stale (\"{}d\"); the aging band would be unreachable",
                staleness.aging.0,
                staleness.stale.0
            );
        }

        Ok(Config {
            documents: DocumentConfig {
                types,
                naming: raw.naming.unwrap_or(Naming {
                    pattern: "{type}-{n:03}-{title}.md".to_string(),
                }),
                sqids,
                reserved,
                github: raw.github,
            },
            filesystem: FilesystemConfig {
                templates: raw.templates.unwrap_or(Templates {
                    dir: ".lazyspec/templates".to_string(),
                }),
            },
            relationships,
            ui: raw.tui.unwrap_or_default(),
            edges,
            ref_count_ceiling,
            certification: raw.certification.unwrap_or_default(),
            agents: raw.agents.unwrap_or_default(),
            skills: raw.skills.unwrap_or_default(),
            web: raw.web,
            git_ref: raw.git_ref.unwrap_or_default(),
            governs: raw.governs.unwrap_or_default(),
            staleness,
            hooks,
            extends: None,
        })
    }

    /// Read `.lazyspec.toml`'s bytes and the `extends` spec found by probing
    /// them, shared by [`Config::load`] and [`Config::load_lenient`] so both
    /// see the same one-liner the same way.
    fn read_source(
        project_root: &std::path::Path,
        fs: &dyn crate::engine::fs::FileSystem,
    ) -> Result<(String, Option<String>)> {
        let path = project_root.join(".lazyspec.toml");
        if !fs.exists(&path) {
            bail!(
                "no .lazyspec.toml found in {}. Run `lazyspec init` to scaffold a config.",
                project_root.display()
            );
        }
        let content = fs.read_to_string(&path)?;
        let extends = extends::probe(&content)?;
        Ok((content, extends))
    }

    /// Resolve an `extends` spec found at `project_root` to the config it
    /// names, dispatching on whether `spec` is a clone URL (ITERATION-443) or
    /// a local directory (ITERATION-441).
    fn load_extended(
        project_root: &std::path::Path,
        fs: &dyn crate::engine::fs::FileSystem,
        spec: &str,
        ops: &dyn crate::engine::git_ref::GitRefOps,
    ) -> Result<Self> {
        if extends::is_url(spec) {
            Self::load_extended_url(project_root, fs, spec, ops)
        } else {
            Self::load_extended_dir(project_root, fs, spec)
        }
    }

    /// The tail shared by [`load_extended_dir`](Self::load_extended_dir) and
    /// [`load_extended_url`](Self::load_extended_url) once each has resolved
    /// its own `root` (a local directory or a clone): read `root`'s
    /// `.lazyspec.toml`, refuse a nested `extends` rather than follow it
    /// (AC6, RFC-072 Non-goals: no recursion), and parse it. Setting
    /// `config.extends` is left to the caller, which alone knows whether
    /// `root` came from a URL.
    fn load_extended_at(
        spec: &str,
        root: &std::path::Path,
        fs: &dyn crate::engine::fs::FileSystem,
    ) -> Result<Self> {
        let config_path = Extends::config_path(root);
        if !fs.exists(&config_path) {
            bail!(
                "extends = \"{}\" resolves to {}, which has no .lazyspec.toml",
                spec,
                root.display()
            );
        }
        let content = fs.read_to_string(&config_path)?;
        if extends::probe(&content)?.is_some() {
            bail!(
                "extends chain: {} itself declares extends; a config declaring extends may not itself be extended",
                root.display()
            );
        }
        Self::parse(&content)
    }

    /// `spec` resolved to a directory (AC7), that directory's
    /// `.lazyspec.toml` read and parsed, with a nested `extends` refused
    /// rather than followed (AC6, RFC-072 Non-goals: no recursion).
    fn load_extended_dir(
        project_root: &std::path::Path,
        fs: &dyn crate::engine::fs::FileSystem,
        spec: &str,
    ) -> Result<Self> {
        let resolved = extends::resolve_dir(project_root, spec);
        let mut config = Self::load_extended_at(spec, &resolved, fs)?;
        config.extends = Some(Extends {
            root: resolved,
            ..Default::default()
        });
        Ok(config)
    }

    /// `spec` split into its clone URL and optional branch fragment
    /// (ITERATION-443): clone under the *local* `.lazyspec/cache/config/` on
    /// first load, reuse the existing clone thereafter (AC8), then read and
    /// parse that clone's `.lazyspec.toml` exactly as the dir branch does.
    fn load_extended_url(
        project_root: &std::path::Path,
        fs: &dyn crate::engine::fs::FileSystem,
        spec: &str,
        ops: &dyn crate::engine::git_ref::GitRefOps,
    ) -> Result<Self> {
        let (url, branch) = extends::split_fragment(spec);
        let clone_root = project_root.join(".lazyspec/cache/config");
        if !fs.exists(&clone_root) {
            crate::engine::store::ensure_cache_gitignored(project_root, fs)?;
            ops.clone_repo(url, branch, &clone_root).with_context(|| {
                format!(
                    "cloning {url} ({}) for extends",
                    branch.unwrap_or("default branch")
                )
            })?;
        }
        let mut config = Self::load_extended_at(spec, &clone_root, fs)?;
        // Only a cache-backed or `git` store resolves into
        // `.lazyspec/cache/<name>` (`doc_root`), which can actually collide
        // with the config clone under `.lazyspec/cache/config`; a
        // `filesystem` type named `config` lives at its own `dir` and never
        // touches the cache.
        if config
            .type_by_name("config")
            .is_some_and(|t| t.store != StoreBackend::Filesystem)
        {
            bail!(
                "extends = \"{}\" clones into .lazyspec/cache/config, which collides with a type named `config`; rename that type",
                spec
            );
        }
        config.extends = Some(Extends {
            root: clone_root,
            remote: Some(url.to_string()),
            branch: branch.map(str::to_string),
        });
        Ok(config)
    }

    pub fn load(
        project_root: &std::path::Path,
        fs: &dyn crate::engine::fs::FileSystem,
    ) -> Result<Self> {
        Self::load_with_git(project_root, fs, &crate::engine::git_ref::GitCli)
    }

    /// [`Config::load`] with the `GitRefOps` seam exposed (ITERATION-443), so
    /// a URL `extends` can be cloned through a fake in unit tests rather than
    /// spawning real git. `load` is the `GitCli` default, as `Store::load` is
    /// for [`Store::load_with_fs`](crate::engine::store::Store::load_with_fs).
    pub fn load_with_git(
        project_root: &std::path::Path,
        fs: &dyn crate::engine::fs::FileSystem,
        ops: &dyn crate::engine::git_ref::GitRefOps,
    ) -> Result<Self> {
        let (content, extends) = Self::read_source(project_root, fs)?;
        match extends {
            None => Self::parse(&content),
            Some(spec) => Self::load_extended(project_root, fs, &spec, ops),
        }
    }

    /// Lenient counterpart of [`Config::load`], used only by `fix --config`.
    /// Reads `.lazyspec.toml` without enforcing the strict `[[relationships]]`
    /// requirement, so the migration can repair the very config strict load
    /// would reject. An `extends` one-liner has no `[[relationships]]` to be
    /// lenient about, so it loads exactly as `load` does.
    pub fn load_lenient(
        project_root: &std::path::Path,
        fs: &dyn crate::engine::fs::FileSystem,
    ) -> Result<Self> {
        Self::load_lenient_with_git(project_root, fs, &crate::engine::git_ref::GitCli)
    }

    /// [`Config::load_lenient`] with the `GitRefOps` seam exposed, mirroring
    /// [`Config::load_with_git`].
    pub fn load_lenient_with_git(
        project_root: &std::path::Path,
        fs: &dyn crate::engine::fs::FileSystem,
        ops: &dyn crate::engine::git_ref::GitRefOps,
    ) -> Result<Self> {
        let (content, extends) = Self::read_source(project_root, fs)?;
        match extends {
            None => Self::parse_lenient(&content),
            Some(spec) => Self::load_extended(project_root, fs, &spec, ops),
        }
    }

    pub fn to_toml(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }

    pub fn type_by_name(&self, name: &str) -> Option<&TypeDef> {
        self.documents.types.iter().find(|t| t.name == name)
    }

    /// The extended root when this config declared `extends`, `root`
    /// otherwise -- what a type's `dir` and the templates dir resolve
    /// against; see [`doc_root`](crate::engine::store::doc_root) for what
    /// does and does not move under `extends` (RFC-072 Decision 4).
    pub fn docs_root(&self, root: &std::path::Path) -> std::path::PathBuf {
        self.extends
            .as_ref()
            .map_or_else(|| root.to_path_buf(), |e| e.root.clone())
    }

    /// The relationship declared under the canonical `name`, if any.
    pub fn relationship_by_name(&self, name: &str) -> Option<&RelationshipDef> {
        self.relationships.iter().find(|r| r.name == name)
    }

    /// The relationship whose `github_native` edge equals `native` (e.g.
    /// `"milestone"`), if one is declared. Lets fetch resolve the rel name to
    /// surface a native association under rather than hardcoding `targets`.
    pub fn relationship_by_github_native(&self, native: &str) -> Option<&RelationshipDef> {
        self.relationships
            .iter()
            .find(|r| r.github_native.as_deref() == Some(native))
    }

    /// The declared inverse keyword for a canonical relationship `name`, if it
    /// is directional. Symmetric relationships return `None`.
    pub fn inverse_of(&self, name: &str) -> Option<&str> {
        self.relationship_by_name(name)
            .and_then(|r| r.inverse.as_deref())
    }

    /// All link/unlink keywords the config declares: each relationship `name`
    /// followed by each declared `inverse`. The source of truth for both shell
    /// completion and the TUI link-editor cycler.
    pub fn relationship_keywords(&self) -> Vec<String> {
        let mut keywords: Vec<String> = self.relationships.iter().map(|r| r.name.clone()).collect();
        keywords.extend(self.relationships.iter().filter_map(|r| r.inverse.clone()));
        keywords
    }

    /// Resolve a link/unlink keyword against the registry. A keyword matching a
    /// declared `name` resolves to `(name, false)` (not flipped); a keyword
    /// matching some declared `inverse` resolves to that name `(name, true)`
    /// (direction flipped). An unknown keyword is an error naming it. The
    /// config registry is the sole source of relationship names and inverses.
    pub fn resolve_relationship(&self, keyword: &str) -> Result<(String, bool)> {
        let keyword = keyword.to_lowercase();
        if let Some(rel) = self.relationship_by_name(&keyword) {
            return Ok((rel.name.clone(), false));
        }
        if let Some(rel) = self
            .relationships
            .iter()
            .find(|r| r.inverse.as_deref() == Some(keyword.as_str()))
        {
            return Ok((rel.name.clone(), true));
        }
        bail!(
            "unknown relationship \"{}\" (not declared in [[relationships]])",
            keyword
        )
    }
}

impl TypeDef {
    pub fn make_id(&self, suffix: impl std::fmt::Display) -> String {
        format!("{}-{}", self.prefix, suffix)
    }

    /// True iff `status` names one of this type's effective lifecycle states
    /// (declared, or the store's canonical lifecycle when none is declared).
    pub fn accepts_status(&self, status: &Status) -> bool {
        self.effective_lifecycle()
            .states
            .iter()
            .any(|s| s == status.as_str())
    }

    /// The lifecycle to use for status derivation, transition gating, and the DAG:
    /// the declared `lifecycle` when it names any states, else the store backend's
    /// canonical lifecycle (github `open`/`closed`). A declared lifecycle always
    /// wins; a store with no canonical lifecycle leaves the (possibly empty)
    /// declared one untouched. Consult this rather than `self.lifecycle` directly
    /// wherever a github-backed type's states must reflect the remote.
    pub fn effective_lifecycle(&self) -> std::borrow::Cow<'_, Lifecycle> {
        use std::borrow::Cow;
        if !self.lifecycle.states.is_empty() {
            return Cow::Borrowed(&self.lifecycle);
        }
        match self.store.canonical_lifecycle() {
            Some(lc) => Cow::Owned(lc),
            None => Cow::Borrowed(&self.lifecycle),
        }
    }

    /// The GitHub label identifying this type's issues: the configured
    /// `label_override` if set, else the default `lazyspec:{name}`.
    pub fn github_label(&self) -> String {
        self.label_override
            .clone()
            .unwrap_or_else(|| crate::engine::gh::type_label(&self.name))
    }

    /// The GitHub labels to attach when creating this type's issues. Setting
    /// either classification signal (`github_issue_tag`, `github_issue_type`)
    /// opts the type out of the `lazyspec:{name}` identity label, mirroring the
    /// read side: [`crate::engine::issue_body::extract_type_and_tags`] skips the
    /// identity label once either is configured, so attaching it on create would
    /// stamp issues with a label nothing matches on. Such types get only their
    /// `github_issue_tag`, if one is set. Types with neither signal keep the
    /// identity label (`github_label`).
    pub fn github_create_labels(&self) -> Vec<String> {
        if self.github_issue_tag.is_some() || self.github_issue_type.is_some() {
            self.github_issue_tag.clone().into_iter().collect()
        } else {
            vec![self.github_label()]
        }
    }

    /// Resolve a lazyspec name to the ClickUp custom-field uuid holding it (the
    /// *write* direction). `None` when no `clickup_custom_field_map` is
    /// configured or the name is unmapped.
    pub fn clickup_field_id(&self, name: &str) -> Option<&str> {
        self.clickup_custom_field_map
            .as_ref()?
            .get(name)
            .map(String::as_str)
    }

    /// Resolve a ClickUp custom-field uuid back to the lazyspec name it holds
    /// (the *decode* direction). `None` when no `clickup_custom_field_map` is
    /// configured or no mapping points at that uuid.
    pub fn clickup_field_name(&self, field_id: &str) -> Option<&str> {
        self.clickup_custom_field_map
            .as_ref()?
            .iter()
            .find(|(_, uuid)| uuid.as_str() == field_id)
            .map(|(name, _)| name.as_str())
    }
}

#[cfg(any(test, feature = "test-support"))]
impl TypeDef {
    /// A `[[types]]` entry with every field at its default, for a test that
    /// cares about one or two of them. Spread it (`..TypeDef::test_fixture(..)`)
    /// rather than naming every field: a new key on `TypeDef` should not charge
    /// a mechanical edit to every fixture in the suite (STORY-277).
    pub fn test_fixture(name: &str, store: StoreBackend) -> TypeDef {
        TypeDef {
            name: name.to_string(),
            plural: format!("{}s", name),
            dir: format!("docs/{}", name),
            prefix: name.to_uppercase(),
            icon: None,
            numbering: NumberingStrategy::default(),
            subdirectory: false,
            store,
            singleton: false,
            parent_type: None,
            agents: Vec::new(),
            intent: None,
            authorship: Authorship::default(),
            lifecycle: Lifecycle::default(),
            attributes: Vec::new(),
            label_override: None,
            github_issue_tag: None,
            github_issue_type: None,
            staleness: StalenessDriver::default(),
            status_authority: None,
            clickup_list_id: None,
            clickup_task_type: None,
            clickup_custom_field_map: None,
            remote: None,
            branch: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal valid `[[types]]` + `[[relationships]]` preamble. Strict load
    /// requires at least one type and a `[[relationships]]` block, so tests that
    /// only exercise other sections prepend this.
    const TYPES: &str = r#"
[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"

[[relationships]]
name = "implements"
inverse = "implemented-by"

[[relationships]]
name = "related-to"
"#;

    /// A standalone `[[relationships]]` block for tests that build their own
    /// `[[types]]` inline (which would otherwise trip the strict-load error).
    const RELATIONSHIPS: &str = r#"
[[relationships]]
name = "implements"
inverse = "implemented-by"

[[relationships]]
name = "related-to"
"#;

    fn parse_hooks(hooks: &str) -> Result<Config> {
        Config::parse(&format!("{TYPES}\n{hooks}"))
    }

    #[test]
    fn hooks_parse_with_defaults() {
        let config = parse_hooks(
            "[[hooks]]\nname = \"lint\"\nevent = \"validate\"\nrun = [\".lazyspec/hooks/lint\"]\n",
        )
        .unwrap();
        let hook = &config.hooks[0];
        assert_eq!(hook.event, HookEvent::Validate);
        assert!(hook.applies_to_type("rfc"));
        assert_eq!(hook.timeout(), std::time::Duration::from_secs(30));
    }

    #[test]
    fn pre_transition_hooks_filter_on_from_and_to() {
        let config = parse_hooks(
            "[[hooks]]\nname = \"gate\"\nevent = \"pre-transition\"\ntypes = [\"rfc\"]\nto = \"accepted\"\nrun = [\"x\"]\n",
        )
        .unwrap();
        let hook = &config.hooks[0];
        assert!(hook.applies_to_transition("review", "accepted"));
        assert!(!hook.applies_to_transition("draft", "review"));
    }

    #[test]
    fn hooks_reject_bad_declarations() {
        let cases = [
            (
                "name = \"a\"\nevent = \"validate\"\nrun = []",
                "empty `run`",
            ),
            (
                "name = \"a\"\nevent = \"validate\"\nto = \"x\"\nrun = [\"x\"]",
                "from`/`to",
            ),
            (
                "name = \"a\"\nevent = \"validate\"\ntypes = [\"nope\"]\nrun = [\"x\"]",
                "unknown type",
            ),
            (
                "name = \"a\"\nevent = \"post-create\"\nrun = [\"x\"]",
                "post-create",
            ),
            (
                "name = \"a\"\nevent = \"validate\"\nkind = \"x\"\nrun = [\"x\"]",
                "kind",
            ),
        ];
        for (body, needle) in cases {
            let err = parse_hooks(&format!("[[hooks]]\n{body}\n")).unwrap_err();
            assert!(format!("{err:#}").contains(needle), "{body}: {err:#}");
        }
        let twice = "[[hooks]]\nname = \"a\"\nevent = \"validate\"\nrun = [\"x\"]\n";
        let err = parse_hooks(&format!("{twice}{twice}")).unwrap_err();
        assert!(err.to_string().contains("more than once"), "{err}");
    }

    #[test]
    fn config_schema_serializes_and_encodes_input_grammar() {
        let schema = config_schema();
        let json = serde_json::to_value(&schema).expect("schema serializes to JSON");

        assert!(
            json["properties"]["types"].is_object(),
            "schema must expose the top-level `types` property"
        );

        // STORY-259 AC5. The retired `[[rules]]` table is not part of the config
        // language any more, so the schema defines no shape for it and offers no
        // key to state it under. `$defs` is asserted as well as `properties`
        // because a schema that still carried the rule shape would go on
        // documenting the retired grammar wherever a reader followed a `$ref`.
        assert!(
            json["$defs"]["ValidationRule"].is_null(),
            "the schema must define no rule shape, got {}",
            json["$defs"]["ValidationRule"]
        );
        assert!(
            json["properties"]["rules"].is_null(),
            "the schema must offer no `rules` key, got {}",
            json["properties"]["rules"]
        );

        let edge_props = &json["$defs"]["EdgeDef"]["properties"];
        for field in ["name", "from", "to", "via", "required", "traversal"] {
            assert!(
                edge_props[field].is_object(),
                "EdgeDef must expose `{field}`, got {edge_props}"
            );
        }
        let type_selector = json["$defs"]["TypeSelectorRepr"].to_string();
        assert!(
            json["$defs"]["TypeSelectorRepr"]["anyOf"].is_array(),
            "a type position must document both the scalar and the list form"
        );
        assert!(
            type_selector.contains('*'),
            "a type position must document the wildcard spelling, got {type_selector}"
        );

        let rel_selector = json["$defs"]["RelSelectorRepr"].to_string();
        assert!(
            json["$defs"]["RelSelectorRepr"]["anyOf"].is_array(),
            "`via` must document both the scalar and the list form, got {rel_selector}"
        );
        assert!(
            rel_selector.contains('*'),
            "`via` must document the wildcard spelling, got {rel_selector}"
        );
    }

    /// Two types and the relationship that joins them, for the `[[edges]]`
    /// tests. Strict load rejects an edge naming anything absent from these.
    const EDGE_PREAMBLE: &str = r#"
[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"

[[types]]
name = "story"
plural = "stories"
dir = "docs/stories"
prefix = "STORY"

[[relationships]]
name = "implements"
inverse = "implemented-by"

[[relationships]]
name = "related-to"
inverse = "related-to"
"#;

    /// One `parent-child` constraint stated the old way, and the same
    /// constraint stated as the `[[edges]]` row it translates to. The pair is
    /// one predicate over two config shapes: strict load refuses the first and
    /// accepts the second.
    fn rules_declaration() -> String {
        format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[rules]]
name = "stories-need-rfcs"
shape = "parent-child"
child = "story"
parent = "rfc"
severity = "warning"
"#
        )
    }

    fn edges_declaration() -> String {
        format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-need-rfcs"
from = "story"
to = "rfc"
via = "implements"
required = "warning"
"#
        )
    }

    // STORY-259 AC1: the DAG is declared in one place, so a config still
    // declaring it as `[[rules]]` does not load. ADR-011's pattern: a hard
    // error whose one sentence names the remedy.
    #[test]
    fn strict_load_refuses_a_config_declaring_rules_and_names_fix_config() {
        let error = Config::parse(&rules_declaration()).expect_err("[[rules]] must be refused");

        let message = error.to_string();
        assert!(
            message.contains("[[rules]]"),
            "the error must name the table it refuses, got: {message}"
        );
        assert!(
            message.contains("fix --config"),
            "the error must name the remedy, got: {message}"
        );
    }

    // STORY-259 AC2: the other half of the same predicate. The constraint
    // restated as a row loads, and the row is the one the config declared.
    #[test]
    fn strict_load_accepts_the_same_constraint_stated_as_an_edge() {
        let config = Config::parse(&edges_declaration()).expect("[[edges]] must load");

        assert_eq!(
            config.edges,
            vec![EdgeDef {
                name: "stories-need-rfcs".to_string(),
                from: TypeSelector::Types(vec!["story".to_string()]),
                to: TypeSelector::Types(vec!["rfc".to_string()]),
                via: RelSelector::Named(vec!["implements".to_string()]),
                required: Some(Severity::Warning),
                traversal: None,
            }]
        );
    }

    // ADR-012: the lenient read is the one place strict load is bypassed, and
    // `fix --config` is the only caller. It has to go on ACCEPTING the table the
    // refusal above names, or the remedy the refusal points at could not read
    // the config it is meant to repair. What the blocks say is no longer this
    // module's business -- the migration reads them off the source text
    // (`ops::fix::config`) -- so all that is asserted here is that the read
    // does not fail.
    #[test]
    fn the_lenient_read_still_accepts_the_rules_the_strict_load_refuses() {
        Config::parse_lenient(&rules_declaration()).expect("the lenient read accepts rules");
    }

    // An empty array declares nothing, and `fix --config` finds nothing in it
    // to translate — so refusing it would leave the user with a config the
    // remedy cannot repair.
    #[test]
    fn strict_load_accepts_an_empty_rules_array() {
        Config::parse(&format!("{EDGE_PREAMBLE}\nrules = []\n"))
            .expect("an empty rules array declares nothing");
    }

    #[test]
    fn edge_to_reads_a_scalar_as_a_single_element_list() {
        let with_targets = |to: &str| {
            format!(
                "{EDGE_PREAMBLE}
[[edges]]
name = \"stories-implement-rfcs\"
from = \"story\"
to = {to}
via = \"implements\"
required = \"error\"
"
            )
        };

        let scalar = Config::parse(&with_targets("\"rfc\"")).unwrap();
        let list = Config::parse(&with_targets("[\"rfc\"]")).unwrap();

        assert_eq!(scalar.edges, list.edges);
        assert_eq!(
            scalar.edges[0].to,
            TypeSelector::Types(vec!["rfc".to_string()])
        );
    }

    #[test]
    fn edge_to_reads_a_list_as_the_declared_type_set() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-implement-work"
from = "story"
to = ["story", "rfc"]
via = "implements"
"#
        );

        let config = Config::parse(&toml_str).unwrap();

        assert_eq!(
            config.edges[0].to,
            TypeSelector::Types(vec!["story".to_string(), "rfc".to_string()])
        );
    }

    // An absent `via` must not be read as "any relationship" (ADR-031): the
    // wildcard is explicit, so the omission is an error that has to point at it.
    #[test]
    fn edge_via_reads_a_scalar_as_a_single_element_set() {
        let with_via = |via: &str| {
            format!(
                "{EDGE_PREAMBLE}
[[edges]]
name = \"stories-implement-rfcs\"
from = \"story\"
to = \"rfc\"
via = {via}
"
            )
        };

        let scalar = Config::parse(&with_via("\"implements\"")).unwrap();
        let list = Config::parse(&with_via("[\"implements\"]")).unwrap();

        assert_eq!(scalar.edges, list.edges);
        assert_eq!(
            scalar.edges[0].via,
            RelSelector::Named(vec!["implements".to_string()])
        );
    }

    // ADR-032: a set in `via` is a disjunction over its members, so a row naming
    // two relationships is satisfied by either.
    #[test]
    fn edge_via_reads_a_list_as_the_declared_relationship_set() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-implement-work"
from = "story"
to = "rfc"
via = ["implements", "related-to"]
"#
        );

        let edge = &Config::parse(&toml_str).unwrap().edges[0];

        assert_eq!(
            edge.via,
            RelSelector::Named(vec!["implements".to_string(), "related-to".to_string()])
        );
        assert!(covers(edge, "story", "implements", "rfc"));
        assert!(covers(edge, "story", "related-to", "rfc"));
    }

    // A one-element set and the bare name are the same selector, so the pair
    // must re-emit as the spelling a human writes.
    #[test]
    fn edge_via_re_emits_a_one_element_set_as_a_bare_name() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-implement-rfcs"
from = "story"
to = "rfc"
via = ["implements"]
"#
        );
        let config = Config::parse(&toml_str).unwrap();

        let emitted: toml::Value = toml::from_str(&config.to_toml().unwrap()).unwrap();

        assert_eq!(
            emitted["edges"].as_array().unwrap()[0]["via"],
            toml::Value::from("implements")
        );
    }

    #[test]
    fn edge_via_a_set_holding_an_undeclared_relationship_fails_load() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-supersede-rfcs"
from = "story"
to = ["rfc"]
via = ["implements", "supersedes"]
"#
        );

        let err = Config::parse(&toml_str).unwrap_err().to_string();
        assert!(
            err.contains("supersedes"),
            "names the offending member: {err}"
        );
        assert!(
            err.contains("stories-supersede-rfcs"),
            "names the offending edge: {err}"
        );
    }

    #[test]
    fn edge_without_via_fails_load_naming_the_edge_and_the_wildcard() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-implement-work"
from = "story"
to = "rfc"
"#
        );

        let err = Config::parse(&toml_str).unwrap_err().to_string();

        assert!(
            err.contains("stories-implement-work") && err.contains(r#"via = "*""#),
            "a missing `via` must name the edge and the wildcard spelling, got {err}"
        );
    }

    #[test]
    fn edge_wildcard_positions_parse_to_the_any_selectors() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "general-relatedness"
from = "*"
to = "*"
via = "*"
"#
        );

        let edge = &Config::parse(&toml_str).unwrap().edges[0];

        assert_eq!(edge.from, TypeSelector::Any);
        assert_eq!(edge.to, TypeSelector::Any);
        assert_eq!(edge.via, RelSelector::Any);
    }

    // A position assembled from repeated flags or a picker's set: the lone
    // wildcard is the wildcard, one name is that one name, and the mix the
    // loader refuses inside a list is refused before it can be written.
    #[test]
    fn a_type_position_built_from_names_folds_the_lone_wildcard_and_refuses_a_mix() {
        assert_eq!(
            TypeSelector::from_names(vec![WILDCARD.to_string()]).unwrap(),
            TypeSelector::Any
        );
        assert_eq!(
            TypeSelector::from_names(vec!["story".to_string()]).unwrap(),
            TypeSelector::Types(vec!["story".to_string()])
        );

        let err = TypeSelector::from_names(vec!["story".to_string(), WILDCARD.to_string()])
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(WILDCARD) && err.contains("story"),
            "the refusal must show the wildcard and the name it was mixed with, got {err}"
        );
    }

    // `via` is a set of relationship names on the same terms `to` is a set of
    // type names (ADR-032), so it folds and refuses the same way.
    #[test]
    fn a_via_position_built_from_names_folds_the_lone_wildcard_and_refuses_a_mix() {
        assert_eq!(
            RelSelector::from_names(vec![WILDCARD.to_string()]).unwrap(),
            RelSelector::Any
        );
        assert_eq!(
            RelSelector::from_names(vec!["implements".to_string()]).unwrap(),
            RelSelector::Named(vec!["implements".to_string()])
        );

        let err = RelSelector::from_names(vec![WILDCARD.to_string(), "implements".to_string()])
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(WILDCARD) && err.contains("implements"),
            "the refusal must show the wildcard and the name it was mixed with, got {err}"
        );
    }

    /// ADR-031's question -- does this row cover the concrete edge `from -via->
    /// to` -- asked whole. Production asks it in two halves, because `from`
    /// gates a document and `via`/`to` gate one of its relations.
    fn covers(edge: &EdgeDef, from: &str, via: &str, to: &str) -> bool {
        edge.from.matches(from) && edge.matches_target(via, to)
    }

    // STORY-256 AC1: one wildcard row stands in for every type pair, so the
    // relationship it names is the only thing left doing the matching.
    #[test]
    fn edge_with_wildcard_endpoints_matches_any_type_pair_on_the_named_relationship() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "general-relatedness"
from = "*"
to = "*"
via = "related-to"
"#
        );

        let edge = &Config::parse(&toml_str).unwrap().edges[0];

        for (from, to) in [("story", "rfc"), ("rfc", "story"), ("story", "story")] {
            assert!(
                covers(edge, from, "related-to", to),
                "wildcard endpoints must match {from} -related-to-> {to}"
            );
        }
        assert!(
            !covers(edge, "story", "implements", "rfc"),
            "a concrete `via` must not match another relationship"
        );
    }

    #[test]
    fn edge_with_concrete_positions_matches_only_the_declared_triple() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-implement-rfcs"
from = "story"
to = ["rfc"]
via = "implements"
"#
        );

        let edge = &Config::parse(&toml_str).unwrap().edges[0];

        assert!(covers(edge, "story", "implements", "rfc"));
        assert!(
            !covers(edge, "rfc", "implements", "rfc"),
            "a source type outside `from` must not match"
        );
        assert!(
            !covers(edge, "story", "implements", "story"),
            "a target type outside `to` must not match"
        );
        assert!(
            !covers(edge, "story", "related-to", "rfc"),
            "another relationship must not match"
        );
    }

    #[test]
    fn edge_with_wildcard_via_matches_any_relationship() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-relate-somehow"
from = "story"
to = "*"
via = "*"
"#
        );

        let edge = &Config::parse(&toml_str).unwrap().edges[0];

        assert!(covers(edge, "story", "implements", "rfc"));
        assert!(covers(edge, "story", "related-to", "story"));
        assert!(
            !covers(edge, "rfc", "implements", "story"),
            "the concrete `from` still constrains the source type"
        );
    }

    /// Two edges spanning every spelling a human writes, for the `to_toml`
    /// round-trip tests.
    fn wildcard_and_concrete_edges() -> String {
        format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "general-relatedness"
from = "*"
to = "*"
via = "*"

[[edges]]
name = "stories-implement-work"
from = "story"
to = ["story", "rfc"]
via = "implements"

[[edges]]
name = "stories-reach-rfcs-either-way"
from = "story"
to = "rfc"
via = ["implements", "related-to"]
"#
        )
    }

    // Every surface that shows an edge position shares one spelling, so the
    // `init` DAG summary and the TUI settings panel cannot drift. It follows
    // `to_toml`: a wildcard is bare, a lone name is bare, a set is a list.
    #[test]
    fn edge_position_spelling_follows_the_toml_it_was_written_as() {
        let config = Config::parse(&wildcard_and_concrete_edges()).unwrap();

        assert_eq!(config.edges[0].from.spelling(), "*");
        assert_eq!(config.edges[0].via.spelling(), "*");
        assert_eq!(config.edges[1].from.spelling(), "story");
        assert_eq!(config.edges[1].to.spelling(), "[story, rfc]");
        assert_eq!(config.edges[1].via.spelling(), "implements");
        assert_eq!(config.edges[2].via.spelling(), "[implements, related-to]");
    }

    // A `via` naming nothing matches no relationship (ADR-032), which is the
    // opposite of the wildcard: spelling both `*` would tell a reader the row
    // does the reverse of what it does.
    #[test]
    fn an_empty_edge_position_is_not_spelled_as_the_wildcard() {
        assert_eq!(RelSelector::Named(Vec::new()).spelling(), "[]");
        assert_eq!(TypeSelector::Types(Vec::new()).spelling(), "[]");
        assert_eq!(RelSelector::Any.spelling(), "*");
    }

    // `Config::to_toml` backs the config writers in `src/cli/config.rs`, so a
    // `"*"` that came back as `["*"]` would be propagated into a user's file.
    #[test]
    fn edge_selectors_re_emit_the_toml_spelling_they_were_written_in() {
        let config = Config::parse(&wildcard_and_concrete_edges()).unwrap();

        let emitted: toml::Value = toml::from_str(&config.to_toml().unwrap()).unwrap();
        let edges = emitted["edges"].as_array().unwrap();

        assert_eq!(edges[0]["from"], toml::Value::from("*"));
        assert_eq!(edges[0]["to"], toml::Value::from("*"));
        assert_eq!(edges[0]["via"], toml::Value::from("*"));
        assert_eq!(edges[1]["from"], toml::Value::from("story"));
        assert_eq!(edges[1]["to"], toml::Value::from(vec!["story", "rfc"]));
        assert_eq!(edges[1]["via"], toml::Value::from("implements"));
        assert_eq!(
            edges[2]["via"],
            toml::Value::from(vec!["implements", "related-to"])
        );
    }

    #[test]
    fn edge_selectors_survive_a_to_toml_round_trip() {
        let config = Config::parse(&wildcard_and_concrete_edges()).unwrap();

        let reparsed = Config::parse(&config.to_toml().unwrap()).unwrap();

        assert_eq!(reparsed.edges, config.edges);
    }

    // ADR-030 moves the traversal role off the relationship name and onto the
    // individual row. A row silent on it joins no walk, which is a different
    // thing from joining one, so the absence has to survive a round trip as an
    // absence rather than as a default.
    #[test]
    fn edge_traversal_round_trips_with_an_absent_role_omitted() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-implement-rfcs"
from = "story"
to = "rfc"
via = "implements"
traversal = "chain"

[[edges]]
name = "general-relatedness"
from = "*"
to = "*"
via = "related-to"
traversal = "related"

[[edges]]
name = "stories-implement-stories"
from = "story"
to = "story"
via = "implements"
"#
        );

        let config = Config::parse(&toml_str).unwrap();

        assert_eq!(config.edges[0].traversal, Some(Traversal::Chain));
        assert_eq!(config.edges[1].traversal, Some(Traversal::Related));
        assert_eq!(config.edges[2].traversal, None);

        let emitted = config.to_toml().unwrap();
        let edges = toml::from_str::<toml::Value>(&emitted).unwrap()["edges"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(edges[0]["traversal"], toml::Value::from("chain"));
        assert_eq!(edges[1]["traversal"], toml::Value::from("related"));
        assert!(
            edges[2].get("traversal").is_none(),
            "skip_serializing_if must omit an absent traversal: {emitted}"
        );
        assert_eq!(Config::parse(&emitted).unwrap().edges, config.edges);
    }

    #[test]
    fn config_without_an_edge_table_loads_with_no_edges() {
        let config = Config::parse(TYPES).unwrap();
        assert!(config.edges.is_empty());
    }

    #[test]
    fn edge_targeting_an_undeclared_type_fails_load() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-implement-spikes"
from = "story"
to = ["spike"]
via = "implements"
"#
        );

        let err = Config::parse(&toml_str).unwrap_err().to_string();
        assert!(err.contains("spike"), "names the unknown type: {err}");
        assert!(
            err.contains("stories-implement-spikes"),
            "names the offending edge: {err}"
        );
    }

    #[test]
    fn edge_sourced_from_an_undeclared_type_fails_load() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "spikes-implement-rfcs"
from = "spike"
to = ["rfc"]
via = "implements"
"#
        );

        let err = Config::parse(&toml_str).unwrap_err().to_string();
        assert!(err.contains("spike"), "names the unknown type: {err}");
        assert!(
            err.contains("spikes-implement-rfcs"),
            "names the offending edge: {err}"
        );
    }

    // `["*"]` is a list whose one member happens to be the wildcard spelling,
    // and a list is read as type names. Reporting `"*"` as an undeclared type
    // sends the reader to `[[types]]` to declare a type they never meant.
    #[test]
    fn edge_with_a_wildcard_inside_a_list_says_how_to_spell_a_wildcard() {
        for position in ["from", "to"] {
            let toml_str = format!(
                "{EDGE_PREAMBLE}
[[edges]]
name = \"listed-wildcard\"
from = {}
to = {}
via = \"implements\"
",
                if position == "from" {
                    "[\"*\"]"
                } else {
                    "\"story\""
                },
                if position == "to" {
                    "[\"*\"]"
                } else {
                    "\"rfc\""
                },
            );

            let err = Config::parse(&toml_str).unwrap_err().to_string();
            assert!(
                err.contains("listed-wildcard"),
                "names the offending edge: {err}"
            );
            assert!(
                err.contains(&format!("{position} = \"*\"")),
                "shows the bare-string spelling for `{position}`: {err}"
            );
            assert!(
                !err.contains("not declared in [[types]]"),
                "must not send the reader to [[types]]: {err}"
            );
        }
    }

    // `via` is a set of relationship names on the same terms `to` is a set of
    // type names, so a wildcard written inside one misdirects the same way.
    #[test]
    fn edge_with_a_wildcard_inside_a_via_list_says_how_to_spell_a_wildcard() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "listed-wildcard-via"
from = "story"
to = "rfc"
via = ["*"]
"#
        );

        let err = Config::parse(&toml_str).unwrap_err().to_string();

        assert!(
            err.contains("listed-wildcard-via"),
            "names the offending edge: {err}"
        );
        assert!(
            err.contains(r#"via = "*""#),
            "shows the bare-string spelling: {err}"
        );
        assert!(
            !err.contains("not declared in [[relationships]]"),
            "must not send the reader to [[relationships]]: {err}"
        );
    }

    // ADR-031 keeps `name` mandatory so an error can identify a row by it, and
    // `config_write` addresses rows by name when it reconciles `[[edges]]`.
    // Two rows sharing one leave both readers unable to say which row they mean.
    #[test]
    fn two_edges_sharing_a_name_fail_load() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-implement-rfcs"
from = "story"
to = "rfc"
via = "implements"

[[edges]]
name = "stories-implement-rfcs"
from = "rfc"
to = "story"
via = "related-to"
"#
        );

        let err = Config::parse(&toml_str).unwrap_err().to_string();
        assert!(
            err.contains("stories-implement-rfcs"),
            "names the duplicated name: {err}"
        );
        assert!(
            err.contains('1') && err.contains('2'),
            "names both rows: {err}"
        );
    }

    // An empty `name` names the row nothing, so every message about it and every
    // write back to it addresses the empty string.
    #[test]
    fn edge_with_an_empty_name_fails_load() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = ""
from = "story"
to = "rfc"
via = "implements"
"#
        );

        let err = Config::parse(&toml_str).unwrap_err().to_string();
        assert!(err.contains("name"), "names the offending key: {err}");
        assert!(err.contains("empty"), "says what is wrong with it: {err}");
    }

    #[test]
    fn edge_via_an_undeclared_relationship_fails_load() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-supersede-rfcs"
from = "story"
to = ["rfc"]
via = "supersedes"
"#
        );

        let err = Config::parse(&toml_str).unwrap_err().to_string();
        assert!(
            err.contains("supersedes"),
            "names the unknown relationship: {err}"
        );
        assert!(
            err.contains("stories-supersede-rfcs"),
            "names the offending edge: {err}"
        );
    }

    // STORY-256 AC4 / ADR-031: requiring an edge from `*` would demand it of
    // every declared type, including the ones where it is nonsense.
    #[test]
    fn edge_requiring_a_wildcard_source_fails_load() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "everything-relates"
from = "*"
to = "*"
via = "related-to"
required = "error"
"#
        );

        let err = Config::parse(&toml_str).unwrap_err().to_string();

        assert!(
            err.contains("everything-relates"),
            "names the offending edge: {err}"
        );
        assert!(
            err.contains("wildcard `from`"),
            "names the wildcard source as the reason: {err}"
        );
    }

    #[test]
    fn edge_with_a_wildcard_source_and_no_requiredness_loads() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "everything-relates"
from = "*"
to = "*"
via = "related-to"
"#
        );

        let config = Config::parse(&toml_str).unwrap();

        assert_eq!(config.edges[0].from, TypeSelector::Any);
        assert_eq!(config.edges[0].required, None);
    }

    // STORY-256 AC3 / ADR-031: both rows below score two concrete positions and
    // both cover `story -implements-> rfc`, so nothing picks between their
    // severities.
    #[test]
    fn equally_specific_overlapping_edges_disagreeing_on_severity_fail_load() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-implement-strictly"
from = "story"
to = "*"
via = "implements"
required = "error"

[[edges]]
name = "stories-implement-loosely"
from = "story"
to = ["rfc"]
via = "*"
required = "warning"
"#
        );

        let err = Config::parse(&toml_str).unwrap_err().to_string();

        assert!(
            err.contains("stories-implement-strictly") && err.contains("stories-implement-loosely"),
            "names both conflicting edges: {err}"
        );
        assert!(
            err.contains("required"),
            "names requiredness as the disagreement: {err}"
        );
    }

    // ADR-031: a row that omits `required` states no requiredness, so it ties
    // with nothing. Absence is not a disagreement, and requiredness comes from
    // the row that states it.
    #[test]
    fn equally_specific_overlapping_edges_where_only_one_states_required_load() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-must-implement-rfcs"
from = "story"
to = "rfc"
via = "implements"
required = "error"

[[edges]]
name = "stories-may-implement-rfcs"
from = "story"
to = "rfc"
via = "implements"
"#
        );

        let config = Config::parse(&toml_str).unwrap();

        assert_eq!(config.edges.len(), 2);
    }

    // RFC-067 §Design's starter shape: a wildcard `related-to` row and a
    // `relation-existence`-shaped demand. One concrete position each, and every
    // position intersects, so `iteration -related-to-> story` is covered by
    // both -- but only one of them states a requiredness, so there is nothing to
    // break a tie over.
    #[test]
    fn a_wildcard_documentation_row_does_not_tie_with_an_equally_specific_demand() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[types]]
name = "iteration"
plural = "iterations"
dir = "docs/iterations"
prefix = "ITERATION"

[[edges]]
name = "iterations-need-something"
from = "iteration"
to = "*"
via = "*"
required = "error"

[[edges]]
name = "general-relatedness"
from = "*"
to = "*"
via = "related-to"
"#
        );

        let config = Config::parse(&toml_str).unwrap();

        assert_eq!(config.edges.len(), 2);
    }

    // The tie is still a load error where both rows state a severity, at the
    // one concrete position ADR-031 §Consequences calls coarse. Both rows name
    // `from` concretely because `required` on a wildcard `from` is rejected
    // first, and their `from` sets intersect on `story`.
    #[test]
    fn two_stated_severities_tie_at_one_concrete_position() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-need-something"
from = "story"
to = "*"
via = "*"
required = "error"

[[edges]]
name = "work-wants-something"
from = ["story", "rfc"]
to = "*"
via = "*"
required = "warning"
"#
        );

        let err = Config::parse(&toml_str).unwrap_err().to_string();

        assert!(
            err.contains("stories-need-something") && err.contains("work-wants-something"),
            "names both conflicting edges: {err}"
        );
        assert!(
            err.contains("equally specific"),
            "gives the tie as the reason: {err}"
        );
    }

    // ADR-031: the more specific row wins, so an overlap across specificity
    // levels is a resolution rather than an ambiguity.
    #[test]
    fn overlapping_edges_of_unequal_specificity_load() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "general-relatedness"
from = "*"
to = "*"
via = "related-to"

[[edges]]
name = "stories-relate-to-rfcs"
from = "story"
to = "rfc"
via = "related-to"
required = "error"
"#
        );

        let config = Config::parse(&toml_str).unwrap();

        assert_eq!(config.edges.len(), 2);
    }

    #[test]
    fn equally_specific_edges_that_cannot_both_match_load() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-implement-rfcs"
from = "story"
to = "rfc"
via = "implements"
required = "error"

[[edges]]
name = "rfcs-relate-to-stories"
from = "rfc"
to = "story"
via = "related-to"
"#
        );

        let config = Config::parse(&toml_str).unwrap();

        assert_eq!(config.edges.len(), 2);
    }

    #[test]
    fn equally_specific_overlapping_edges_agreeing_on_requiredness_load() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-implement-strictly"
from = "story"
to = "*"
via = "implements"
required = "error"

[[edges]]
name = "stories-implement-rfcs-strictly"
from = "story"
to = ["rfc"]
via = "*"
required = "error"
"#
        );

        let config = Config::parse(&toml_str).unwrap();

        assert_eq!(config.edges.len(), 2);
    }

    // STORY-257 AC3 / ADR-031: traversal composes, so two rows that can match
    // `story -implements-> rfc` and name different roles have no resolution.
    // Both rows below score two concrete positions.
    #[test]
    fn equally_specific_overlapping_edges_disagreeing_on_traversal_fail_load() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-chain-through-implements"
from = "story"
to = "*"
via = "implements"
traversal = "chain"

[[edges]]
name = "stories-relate-to-rfcs"
from = "story"
to = ["rfc"]
via = "*"
traversal = "related"
"#
        );

        let err = Config::parse(&toml_str).unwrap_err().to_string();

        assert!(
            err.contains("stories-chain-through-implements")
                && err.contains("stories-relate-to-rfcs"),
            "names both conflicting edges: {err}"
        );
        assert!(
            err.contains("traversal"),
            "names traversal as the disagreement: {err}"
        );
    }

    // ADR-031: unlike requiredness, traversal does not resolve by specificity.
    // The concrete row below scores three and the wildcard row one, and that
    // gap still leaves no answer for the edge they both cover.
    #[test]
    fn overlapping_edges_of_unequal_specificity_disagreeing_on_traversal_fail_load() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "general-relatedness"
from = "*"
to = "*"
via = "related-to"
traversal = "related"

[[edges]]
name = "stories-chain-to-rfcs"
from = "story"
to = "rfc"
via = "related-to"
traversal = "chain"
"#
        );

        let err = Config::parse(&toml_str).unwrap_err().to_string();

        assert!(
            err.contains("general-relatedness") && err.contains("stories-chain-to-rfcs"),
            "names both conflicting edges: {err}"
        );
        assert!(
            err.contains("traversal"),
            "names traversal as the disagreement: {err}"
        );
    }

    // ADR-031: a row silent on `traversal` states no role, so it disagrees with
    // nothing -- the same conclusion the ADR reaches for an absent `required`.
    // Silence is not "chain by default" and does not become the other row's
    // role either, so each row keeps what it wrote.
    #[test]
    fn overlapping_edges_where_only_one_states_traversal_load() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-chain-to-rfcs"
from = "story"
to = "rfc"
via = "implements"
traversal = "chain"

[[edges]]
name = "stories-may-implement-anything"
from = "story"
to = "*"
via = "implements"
"#
        );

        let config = Config::parse(&toml_str).unwrap();

        assert_eq!(config.edges[0].traversal, Some(Traversal::Chain));
        assert_eq!(config.edges[1].traversal, None);
    }

    // ADR-031: an edge walks if any matching row gives it a role, so two rows
    // naming the *same* role compose rather than colliding.
    #[test]
    fn overlapping_edges_agreeing_on_traversal_each_keep_the_shared_role() {
        let toml_str = format!(
            "{EDGE_PREAMBLE}{}",
            r#"
[[edges]]
name = "stories-chain-through-implements"
from = "story"
to = "*"
via = "implements"
traversal = "chain"

[[edges]]
name = "stories-chain-to-rfcs"
from = "story"
to = ["rfc"]
via = "*"
traversal = "chain"
"#
        );

        let config = Config::parse(&toml_str).unwrap();

        assert_eq!(config.edges[0].traversal, Some(Traversal::Chain));
        assert_eq!(config.edges[1].traversal, Some(Traversal::Chain));
    }

    #[test]
    fn test_store_backend_display() {
        assert_eq!(StoreBackend::Filesystem.to_string(), "filesystem");
        assert_eq!(StoreBackend::GithubIssues.to_string(), "github-issues");
    }

    #[test]
    fn test_certification_default_when_absent() {
        let config = Config::parse(TYPES).unwrap();
        assert!(config.certification.normalize);
        assert!(config.certification.overrides.is_empty());
    }

    #[test]
    fn test_certification_explicit_true() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[certification]
normalize = true
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        assert!(config.certification.normalize);
    }

    #[test]
    fn test_certification_explicit_false() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[certification]
normalize = false
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        assert!(!config.certification.normalize);
    }

    #[test]
    fn test_certification_override_disables_normalize() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[certification]
normalize = true

[certification.overrides."docs/specs/SPEC-007"]
normalize = false
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        assert!(!config.certification.should_normalize("docs/specs/SPEC-007"));
    }

    #[test]
    fn test_certification_override_does_not_affect_other_specs() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[certification]
normalize = true

[certification.overrides."docs/specs/SPEC-007"]
normalize = false
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        assert!(config.certification.should_normalize("docs/specs/SPEC-008"));
    }

    #[test]
    fn test_should_normalize_falls_back_to_global() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[certification]
normalize = false
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        assert!(!config.certification.should_normalize("docs/specs/SPEC-001"));
    }

    #[test]
    fn test_store_backend_defaults_to_filesystem() {
        let toml_str = r#"
[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"
"#;
        let config = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap();
        assert_eq!(config.documents.types[0].store, StoreBackend::Filesystem);
    }

    #[test]
    fn test_store_backend_parses_github_issues() {
        let toml_str = r#"
[github]
repo = "owner/repo"

[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"
store = "github-issues"
"#;
        let config = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap();
        assert_eq!(config.documents.types[0].store, StoreBackend::GithubIssues);
    }

    #[test]
    fn test_store_backend_parses_filesystem_explicit() {
        let toml_str = r#"
[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"
store = "filesystem"
"#;
        let config = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap();
        assert_eq!(config.documents.types[0].store, StoreBackend::Filesystem);
    }

    #[test]
    fn test_store_backend_mixed_types() {
        let toml_str = r#"
[github]
repo = "owner/repo"

[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"

[[types]]
name = "story"
plural = "stories"
dir = "docs/stories"
prefix = "STORY"
store = "github-issues"
"#;
        let config = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap();
        assert_eq!(config.documents.types[0].store, StoreBackend::Filesystem);
        assert_eq!(config.documents.types[1].store, StoreBackend::GithubIssues);
    }

    #[test]
    fn test_github_config_defaults() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[github]
repo = "owner/repo"
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        let gh = config.documents.github.unwrap();
        assert_eq!(gh.repo.as_deref(), Some("owner/repo"));
        assert_eq!(gh.cache_ttl, 60);
    }

    #[test]
    fn test_github_config_custom_cache_ttl() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[github]
repo = "owner/repo"
cache_ttl = 120
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        let gh = config.documents.github.unwrap();
        assert_eq!(gh.cache_ttl, 120);
    }

    #[test]
    fn test_github_config_absent_when_not_needed() {
        let toml_str = r#"
[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"
store = "filesystem"
"#;
        let config = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap();
        assert!(config.documents.github.is_none());
    }

    #[test]
    fn test_github_issues_without_github_section_fails() {
        let toml_str = r#"
[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"
store = "github-issues"
"#;
        let err = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap_err();
        assert!(
            err.to_string().contains("[github] section"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn github_issues_types_filters_by_store_backend() {
        let toml_str = r#"
[github]
repo = "owner/repo"

[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"

[[types]]
name = "story"
plural = "stories"
dir = "docs/stories"
prefix = "STORY"
store = "github-issues"

[[types]]
name = "adr"
plural = "adrs"
dir = "docs/adrs"
prefix = "ADR"
store = "github-issues"
"#;
        let config = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap();
        assert_eq!(config.documents.github_issues_types(), vec!["story", "adr"]);
    }

    #[test]
    fn github_issues_types_empty_when_all_filesystem() {
        let config = Config::default();
        assert!(config.documents.github_issues_types().is_empty());
    }

    #[test]
    fn has_github_issues_types_true_when_present() {
        let toml_str = r#"
[github]
repo = "owner/repo"

[[types]]
name = "story"
plural = "stories"
dir = "docs/stories"
prefix = "STORY"
store = "github-issues"
"#;
        let config = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap();
        assert!(config.documents.has_github_issues_types());
    }

    #[test]
    fn has_github_issues_types_false_when_filesystem_only() {
        let config = Config::default();
        assert!(!config.documents.has_github_issues_types());
    }

    #[test]
    fn test_make_id_basic() {
        let td = TypeDef::test_fixture("story", StoreBackend::Filesystem);
        assert_eq!(td.make_id(42), "STORY-42");
    }

    #[test]
    fn test_make_id_with_zero_padded_suffix() {
        let td = TypeDef::test_fixture("rfc", StoreBackend::Filesystem);
        assert_eq!(td.make_id(format_args!("{:03}", 7)), "RFC-007");
    }

    #[test]
    fn test_make_id_with_string_suffix() {
        let td = TypeDef::test_fixture("adr", StoreBackend::Filesystem);
        assert_eq!(td.make_id("abc"), "ADR-abc");
    }

    #[test]
    fn test_github_issues_without_repo_parses() {
        let toml_str = r#"
[github]
cache_ttl = 30

[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"
store = "github-issues"
"#;
        let config = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap();
        let gh = config.documents.github.unwrap();
        assert!(gh.repo.is_none());
    }

    #[test]
    fn test_store_backend_display_git_ref() {
        assert_eq!(StoreBackend::GitRef.to_string(), "git-ref");
    }

    #[test]
    fn test_store_backend_display_git() {
        assert_eq!(StoreBackend::Git.to_string(), "git");
    }

    // STORY-281 AC7 / RFC-072 "The git store": `store = "git"` carries a clone
    // URL and an optional branch as two keys on the type table.
    #[test]
    fn test_store_backend_parses_git_with_remote_and_branch() {
        let toml_str = r#"
[[types]]
name = "spec"
plural = "specs"
dir = "docs/specs"
prefix = "SPEC"
store = "git"
remote = "git@github.com:org/shared-specs.git"
branch = "main"
"#;
        let config = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap();
        let spec = &config.documents.types[0];
        assert_eq!(spec.store, StoreBackend::Git);
        assert_eq!(
            spec.remote.as_deref(),
            Some("git@github.com:org/shared-specs.git")
        );
        assert_eq!(spec.branch.as_deref(), Some("main"));
    }

    #[test]
    fn test_git_store_without_remote_errors_naming_the_type() {
        let toml_str = r#"
[[types]]
name = "spec"
plural = "specs"
dir = "docs/specs"
prefix = "SPEC"
store = "git"
"#;
        let err = Config::parse(&format!("{toml_str}{RELATIONSHIPS}"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("\"spec\""), "names the type: {err}");
        assert!(err.contains("remote"), "names the missing key: {err}");
    }

    #[test]
    fn test_remote_on_non_git_store_errors() {
        let toml_str = r#"
[[types]]
name = "spec"
plural = "specs"
dir = "docs/specs"
prefix = "SPEC"
remote = "git@github.com:org/shared-specs.git"
"#;
        let err = Config::parse(&format!("{toml_str}{RELATIONSHIPS}"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("\"spec\""), "names the type: {err}");
        assert!(
            err.contains("store = \"filesystem\""),
            "names the store: {err}"
        );
    }

    #[test]
    fn test_git_store_with_absolute_dir_errors() {
        let toml_str = r#"
[[types]]
name = "spec"
plural = "specs"
dir = "/tmp/x/specs"
prefix = "SPEC"
store = "git"
remote = "git@github.com:org/shared-specs.git"
"#;
        let err = Config::parse(&format!("{toml_str}{RELATIONSHIPS}"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("\"spec\""), "names the type: {err}");
        assert!(err.contains("/tmp/x/specs"), "names the dir: {err}");
    }

    #[test]
    fn test_store_backend_display_github_milestones() {
        assert_eq!(
            StoreBackend::GithubMilestones.to_string(),
            "github-milestones"
        );
    }

    #[test]
    fn test_store_backend_parses_github_milestones() {
        let toml_str = r#"
[github]
repo = "owner/repo"

[[types]]
name = "milestone"
plural = "milestones"
dir = "docs/milestones"
prefix = "MILESTONE"
store = "github-milestones"
"#;
        let config = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap();
        assert_eq!(
            config.documents.types[0].store,
            StoreBackend::GithubMilestones
        );
    }

    #[test]
    fn test_store_backend_display_github_projects() {
        assert_eq!(StoreBackend::GithubProjects.to_string(), "github-projects");
    }

    #[test]
    fn test_store_backend_parses_github_projects() {
        let toml_str = r#"
[github]
repo = "owner/repo"

[[types]]
name = "project"
plural = "projects"
dir = "docs/projects"
prefix = "PROJECT"
store = "github-projects"
"#;
        let config = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap();
        assert_eq!(
            config.documents.types[0].store,
            StoreBackend::GithubProjects
        );
    }

    #[test]
    fn test_github_projects_without_github_section_fails() {
        let toml_str = r#"
[[types]]
name = "project"
plural = "projects"
dir = "docs/projects"
prefix = "PROJECT"
store = "github-projects"
"#;
        let err = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap_err();
        assert!(err.to_string().contains("[github] section"), "got: {err}");
    }

    #[test]
    fn relationship_github_native_membership_round_trips() {
        let toml_str = r#"
[[types]]
name = "story"
plural = "stories"
dir = "docs/stories"
prefix = "STORY"

[[relationships]]
name = "member-of"
inverse = "has-member"
github_native = "membership"

[[relationships]]
name = "related-to"
"#;
        let config = Config::parse(toml_str).unwrap();
        let rel = config.relationship_by_name("member-of").unwrap();
        assert_eq!(rel.github_native.as_deref(), Some("membership"));
        let emitted = config.to_toml().unwrap();
        assert!(
            emitted.contains("github_native = \"membership\""),
            "{emitted}"
        );
    }

    // STORY-245 AC7: at most one relationship may declare
    // github_native = "sub-issue" -- GitHub sub-issues are single-parent, so two
    // competing relations would fight over the edge. Config load must reject it
    // with a message naming both offending relationships.
    #[test]
    fn two_sub_issue_native_relationships_rejected() {
        let toml_str = r#"
[[types]]
name = "story"
plural = "stories"
dir = "docs/stories"
prefix = "STORY"

[[relationships]]
name = "implements"
inverse = "implemented-by"
github_native = "sub-issue"

[[relationships]]
name = "parent-of"
inverse = "child-of"
github_native = "sub-issue"
"#;
        let err = Config::parse(toml_str).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("sub-issue"),
            "error should mention sub-issue, got: {msg}"
        );
        assert!(
            msg.contains("implements") && msg.contains("parent-of"),
            "error should name both offending relationships, got: {msg}"
        );
    }

    // A single sub-issue-native relationship is fine.
    #[test]
    fn one_sub_issue_native_relationship_ok() {
        let toml_str = r#"
[[types]]
name = "story"
plural = "stories"
dir = "docs/stories"
prefix = "STORY"

[[relationships]]
name = "implements"
inverse = "implemented-by"
github_native = "sub-issue"
"#;
        let config = Config::parse(toml_str).unwrap();
        assert_eq!(
            config
                .relationship_by_name("implements")
                .unwrap()
                .github_native
                .as_deref(),
            Some("sub-issue")
        );
    }

    #[test]
    fn test_github_milestones_without_github_section_fails() {
        let toml_str = r#"
[[types]]
name = "milestone"
plural = "milestones"
dir = "docs/milestones"
prefix = "MILESTONE"
store = "github-milestones"
"#;
        let err = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap_err();
        assert!(err.to_string().contains("[github] section"), "got: {err}");
    }

    #[test]
    fn relationship_github_native_round_trips() {
        let toml_str = r#"
[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"

[[relationships]]
name = "targets"
inverse = "targeted-by"
github_native = "milestone"

[[relationships]]
name = "related-to"
"#;
        let config = Config::parse(toml_str).unwrap();
        let rel = config.relationship_by_name("targets").unwrap();
        assert_eq!(rel.github_native.as_deref(), Some("milestone"));
        // A relationship without the key carries None.
        assert!(config
            .relationship_by_name("related-to")
            .unwrap()
            .github_native
            .is_none());
        // The field survives the to_toml writer.
        let emitted = config.to_toml().unwrap();
        assert!(
            emitted.contains("github_native = \"milestone\""),
            "{emitted}"
        );
    }

    #[test]
    fn test_store_backend_parses_git_ref() {
        let toml_str = r#"
[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"
store = "git-ref"
"#;
        let config = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap();
        assert_eq!(config.documents.types[0].store, StoreBackend::GitRef);
    }

    // STORY-218 AC1: with no [git-ref] table the remote defaults to `origin`.
    #[test]
    fn git_ref_remote_defaults_to_origin() {
        let config = Config::parse(TYPES).unwrap();
        assert_eq!(config.git_ref.remote, "origin");
    }

    // STORY-218 AC1: a [git-ref] remote override is parsed and wins over the default.
    #[test]
    fn git_ref_remote_override_is_honoured() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[git-ref]
remote = "upstream"
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        assert_eq!(config.git_ref.remote, "upstream");
    }

    // RFC-068: an absent [governs] table leaves pinning off with a `.` code root.
    #[test]
    fn governs_defaults_to_off() {
        let config = Config::parse(TYPES).unwrap();
        assert!(config.governs.scope.is_empty());
        assert_eq!(config.governs.unowned, None);
        assert_eq!(config.governs.root, std::path::PathBuf::from("."));
    }

    #[test]
    fn governs_table_is_parsed() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[governs]
scope = ["src/**"]
unowned = "warning"
root = "../app"
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        assert_eq!(config.governs.scope, vec!["src/**".to_string()]);
        assert_eq!(config.governs.unowned, Some(Severity::Warning));
        assert_eq!(config.governs.root, std::path::PathBuf::from("../app"));
    }

    // RFC-069: an absent [staleness] table gives the 90d/180d thresholds.
    #[test]
    fn staleness_defaults_to_ninety_and_one_eighty_days() {
        let config = Config::parse(TYPES).unwrap();
        assert_eq!(config.staleness.aging, Days(90));
        assert_eq!(config.staleness.stale, Days(180));
    }

    #[test]
    fn staleness_table_is_parsed() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[staleness]
aging = "30d"
stale = "60d"
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        assert_eq!(config.staleness.aging, Days(30));
        assert_eq!(config.staleness.stale, Days(60));
    }

    /// `band_by_age` tests `stale` first, so an `aging` above it can never be
    /// reached: everything past `stale` reads stale and nothing reads aging.
    #[test]
    fn staleness_aging_above_stale_is_a_config_error() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[staleness]
aging = "200d"
stale = "100d"
"#
        );
        let err = Config::parse(&toml_str).unwrap_err().to_string();
        assert!(
            err.contains("200d") && err.contains("100d"),
            "unhelpful error: {err}"
        );
    }

    #[test]
    fn staleness_threshold_without_a_day_suffix_is_a_config_error() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[staleness]
aging = "ninety"
"#
        );
        let err = Config::parse(&toml_str).unwrap_err().to_string();
        assert!(
            err.contains("90d") && err.contains("ninety"),
            "unhelpful error: {err}"
        );
    }

    // RFC-069 / STORY-273 AC3: absent means on, at warning. Off has to be
    // written, because absence is already spent on the default.
    #[test]
    fn staleness_finding_defaults_to_warning() {
        let config = Config::parse(TYPES).unwrap();
        assert_eq!(config.staleness.finding, StalenessFinding::Warning);
        assert_eq!(config.staleness.finding.severity(), Some(Severity::Warning));
    }

    #[test]
    fn staleness_finding_parses_its_three_values() {
        for (written, expected, severity) in [
            ("error", StalenessFinding::Error, Some(Severity::Error)),
            (
                "warning",
                StalenessFinding::Warning,
                Some(Severity::Warning),
            ),
            ("off", StalenessFinding::Off, None),
        ] {
            let toml_str = format!("{TYPES}\n[staleness]\nfinding = \"{written}\"\n");
            let config = Config::parse(&toml_str).unwrap();
            assert_eq!(config.staleness.finding, expected, "for {written:?}");
            assert_eq!(config.staleness.finding.severity(), severity);
        }
    }

    #[test]
    fn unknown_staleness_finding_is_a_config_error() {
        let toml_str = format!("{TYPES}\n[staleness]\nfinding = \"loud\"\n");
        let err = Config::parse(&toml_str).unwrap_err().to_string();
        assert!(err.contains("loud"), "unhelpful error: {err}");
    }

    #[test]
    fn type_staleness_driver_parses_and_round_trips() {
        let toml_str = format!(
            "{}{RELATIONSHIPS}",
            r#"
[[types]]
name = "spec"
plural = "specs"
dir = "docs/specs"
prefix = "SPEC"
staleness = "drift"
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        assert_eq!(
            config.type_by_name("spec").unwrap().staleness,
            StalenessDriver::Drift
        );

        let reparsed = Config::parse(&config.to_toml().unwrap()).unwrap();
        let td = reparsed.type_by_name("spec").unwrap();
        assert_eq!(td.staleness, StalenessDriver::Drift);
        let json = serde_json::to_value(td).unwrap();
        assert_eq!(json["staleness"], serde_json::json!("drift"));
    }

    #[test]
    fn type_without_staleness_is_driven_by_age() {
        let config = Config::parse(TYPES).unwrap();
        assert_eq!(
            config.type_by_name("rfc").unwrap().staleness,
            StalenessDriver::Age
        );
    }

    #[test]
    fn unknown_type_staleness_driver_is_a_config_error() {
        let toml_str = format!(
            "{}{RELATIONSHIPS}",
            r#"
[[types]]
name = "spec"
plural = "specs"
dir = "docs/specs"
prefix = "SPEC"
staleness = "evergreen"
"#
        );
        let err = Config::parse(&toml_str).unwrap_err().to_string();
        assert!(err.contains("evergreen"), "unhelpful error: {err}");
    }

    #[test]
    fn test_multiline_config_defaults() {
        let cfg = MultiLineConfig::default();
        assert_eq!(cfg.max_expanded_height, 5);
    }

    #[test]
    fn test_multiline_config_parses_max_expanded_height() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[tui.multiline]
max_expanded_height = 3
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        assert_eq!(config.ui.multiline.max_expanded_height, 3);
    }

    #[test]
    fn test_multiline_config_defaults_when_section_absent() {
        let config = Config::parse(TYPES).unwrap();
        assert_eq!(config.ui.multiline.max_expanded_height, 5);
    }

    #[test]
    fn test_git_ref_does_not_affect_other_backends() {
        let toml_str = r#"
[github]
repo = "owner/repo"

[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"
store = "git-ref"

[[types]]
name = "story"
plural = "stories"
dir = "docs/stories"
prefix = "STORY"
store = "github-issues"

[[types]]
name = "adr"
plural = "adrs"
dir = "docs/adrs"
prefix = "ADR"
"#;
        let config = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap();
        assert_eq!(config.documents.types[0].store, StoreBackend::GitRef);
        assert_eq!(config.documents.types[1].store, StoreBackend::GithubIssues);
        assert_eq!(config.documents.types[2].store, StoreBackend::Filesystem);
    }

    // AC6: missing [[relationships]] block is a hard load error.
    #[test]
    fn parse_without_relationships_block_is_hard_error() {
        let toml_str = r#"
[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"
"#;
        let err = Config::parse(toml_str).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("[[relationships]]"),
            "error should name the missing section, got: {msg}"
        );
        assert!(
            msg.contains("lazyspec fix"),
            "error should point at the fix remedy, got: {msg}"
        );
    }

    // STORY-213 AC4: the c83bb99 outage shape -- a type carrying BOTH an inline
    // `attributes = []` key AND [[types.attributes]] blocks -- is a TOML
    // duplicate-key error before serde ever runs, so the enriched parse error
    // must name the offending type and say how to fix it, on both the strict
    // and lenient (`fix --config`) paths.
    #[test]
    fn duplicate_attributes_key_error_names_the_type() {
        let toml_str = r#"
[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"

[[types]]
name = "bug"
plural = "bugs"
dir = "docs/bugs"
prefix = "BUG"
attributes = []

[[types.attributes]]
name = "severity"
kind = "enum"
values = ["low", "high"]

[[relationships]]
name = "implements"
inverse = "implemented-by"
"#;
        for parse in [Config::parse, Config::parse_lenient] {
            let err = parse(toml_str).unwrap_err();
            let msg = err.to_string();
            assert!(
                msg.contains("\"bug\""),
                "error should name the offending type, got: {msg}"
            );
            assert!(
                msg.contains("attributes = []") && msg.contains("[[types.attributes]]"),
                "error should describe both conflicting forms, got: {msg}"
            );
            assert!(
                msg.contains("line"),
                "error should keep the TOML line context, got: {msg}"
            );
        }
    }

    // A duplicate key unrelated to the attributes shape keeps the plain TOML
    // error (line context included), with no bogus type-naming hint.
    #[test]
    fn unrelated_duplicate_key_keeps_plain_toml_error() {
        let toml_str = r#"
[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
dir = "docs/other"
prefix = "RFC"
"#;
        let err = Config::parse(toml_str).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("duplicate key"), "got: {msg}");
        assert!(!msg.contains("[[types.attributes]]"), "got: {msg}");
    }

    #[test]
    fn parse_with_relationships_block_succeeds() {
        let config = Config::parse(TYPES).unwrap();
        assert!(config.relationship_by_name("implements").is_some());
        assert!(config.relationship_by_name("related-to").is_some());
    }

    #[test]
    fn parse_skills_entry_round_trips() {
        let src = format!("{TYPES}\n[skills]\nentry = \"go\"\n");
        let config = Config::parse(&src).unwrap();
        assert_eq!(config.skills.entry, "go");
    }

    #[test]
    fn parse_without_skills_section_defaults_to_lazy() {
        let config = Config::parse(TYPES).unwrap();
        assert_eq!(config.skills.entry, "lazy");
    }

    // AC1: a [[types]] entry with no `agents` key loads and resolves to an empty
    // action set (agent mode off; not an error).
    #[test]
    fn type_without_agents_key_parses_and_is_empty() {
        let config = Config::parse(TYPES).unwrap();
        let rfc = config.type_by_name("rfc").unwrap();
        assert!(rfc.agents.is_empty());
    }

    // AC2: an explicit empty `agents = []` loads and resolves to an empty action
    // set (off), exactly as an absent key does.
    #[test]
    fn type_with_empty_agents_list_parses_empty() {
        let toml_str = r#"
[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"
agents = []
"#;
        let config = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap();
        assert!(config.type_by_name("rfc").unwrap().agents.is_empty());
    }

    // AC2-shape: a malformed `agents` (not a list of strings) is a strict-load
    // error -- the shape is validated even though empty/absent is allowed.
    #[test]
    fn type_with_malformed_agents_shape_is_error() {
        let as_string = r#"
[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"
agents = "expand"
"#;
        assert!(Config::parse(&format!("{as_string}{RELATIONSHIPS}")).is_err());

        let as_ints = r#"
[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"
agents = [1, 2]
"#;
        assert!(Config::parse(&format!("{as_ints}{RELATIONSHIPS}")).is_err());
    }

    // AC3: a type that declares `agents` with templates assumed loaded carries the
    // declared list through parse in declared order.
    #[test]
    fn type_with_agents_list_parses_in_declared_order() {
        let toml_str = r#"
[[types]]
name = "story"
plural = "stories"
dir = "docs/stories"
prefix = "STORY"
agents = ["expand", "create-children"]
"#;
        let config = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap();
        assert_eq!(
            config.type_by_name("story").unwrap().agents,
            vec!["expand".to_string(), "create-children".to_string()]
        );
    }

    // AC1: an [agents] block with `interactive` parses into config.
    #[test]
    fn agents_config_parses_interactive() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[agents]
interactive = 'claude "$LAZYSPEC_PROMPT"'
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        assert_eq!(
            config.agents.interactive,
            Some("claude \"$LAZYSPEC_PROMPT\"".to_string())
        );
    }

    // AC1: absent [agents] block -> interactive is None (zero-defaults: unavailable).
    #[test]
    fn agents_config_none_when_absent() {
        let config = Config::parse(TYPES).unwrap();
        assert!(config.agents.interactive.is_none());
    }

    // AC4: edge lookup honours declared edges and the `*` wildcard source.
    #[test]
    fn lifecycle_has_edge_honours_declared_edges_and_wildcard() {
        let lc = default_lifecycle();
        assert!(lc.has_edge("draft", "review"));
        assert!(lc.has_edge("review", "accepted"));
        assert!(!lc.has_edge("draft", "accepted"));
        // `* -> superseded` matches any source.
        assert!(lc.has_edge("draft", "superseded"));
        assert!(lc.has_edge("complete", "superseded"));
        // No reverse edge unless declared.
        assert!(!lc.has_edge("review", "draft"));
    }

    #[test]
    fn lifecycle_targets_from_includes_wildcard() {
        let lc = default_lifecycle();
        let from_draft = lc.targets_from("draft");
        assert!(from_draft.contains(&"review"));
        assert!(from_draft.contains(&"superseded"));
        assert!(!from_draft.contains(&"accepted"));
    }

    // STORY-223 AC1: the default lifecycle's remote-open state is its first
    // active state (`draft`) and its remote-closed state is the main-forward-path
    // terminal (`complete`), never the branch terminals `rejected`/`superseded`.
    #[test]
    fn lifecycle_first_active_and_terminal_default() {
        let lc = default_lifecycle();
        assert_eq!(lc.first_active_status(), "draft");
        assert_eq!(lc.terminal_status(), "complete");
    }

    // STORY-223 AC1: a custom lifecycle derives its own first-active and terminal
    // states from its own states/edges.
    #[test]
    fn lifecycle_first_active_and_terminal_custom() {
        let edge = |from: &str, to: &str| Edge {
            from: from.into(),
            to: to.into(),
        };
        let lc = Lifecycle {
            states: vec![
                "backlog".into(),
                "doing".into(),
                "shipped".into(),
                "abandoned".into(),
            ],
            edges: vec![
                edge("backlog", "doing"),
                edge("doing", "shipped"),
                edge("backlog", "abandoned"),
            ],
        };
        assert_eq!(lc.first_active_status(), "backlog");
        // `shipped` is the main-forward-path terminal (backlog->doing->shipped);
        // `abandoned` is a branch terminal and is not selected.
        assert_eq!(lc.terminal_status(), "shipped");
    }

    // With no declared edges the lifecycle is unconstrained: terminal falls back
    // to the last declared state, first-active to the first.
    #[test]
    fn lifecycle_terminal_no_edges_uses_last_state() {
        let lc = Lifecycle {
            states: vec!["a".into(), "b".into(), "c".into()],
            edges: vec![],
        };
        assert_eq!(lc.first_active_status(), "a");
        assert_eq!(lc.terminal_status(), "c");
    }

    // A lifecycle with no states at all falls back to the draft/complete defaults.
    #[test]
    fn lifecycle_first_active_and_terminal_empty_defaults() {
        let lc = Lifecycle::default();
        assert_eq!(lc.first_active_status(), "draft");
        assert_eq!(lc.terminal_status(), "complete");
    }

    // STORY-224 AC1/AC2: a github-backed type with no declared lifecycle resolves
    // to the store's canonical open/closed lifecycle -- bidirectional (empty edges)
    // with open first-active and closed terminal.
    #[test]
    fn effective_lifecycle_github_undeclared_is_open_closed() {
        for store in [StoreBackend::GithubMilestones, StoreBackend::GithubIssues] {
            let td = TypeDef::test_fixture("m", store);
            let lc = td.effective_lifecycle();
            assert_eq!(lc.states, vec!["open".to_string(), "closed".to_string()]);
            assert_eq!(lc.first_active_status(), "open");
            assert_eq!(lc.terminal_status(), "closed");
            // bidirectional DAG: open<->closed both reachable.
            assert!(lc.targets_from("open").contains(&"closed"));
            assert!(lc.targets_from("closed").contains(&"open"));
        }
    }

    // STORY-224 AC3: a declared non-empty lifecycle wins over the store canonical.
    #[test]
    fn effective_lifecycle_declared_wins_over_canonical() {
        let mut td = TypeDef::test_fixture("m", StoreBackend::GithubMilestones);
        td.lifecycle = Lifecycle {
            states: vec!["backlog".into(), "shipped".into()],
            edges: vec![],
        };
        let lc = td.effective_lifecycle();
        assert_eq!(
            lc.states,
            vec!["backlog".to_string(), "shipped".to_string()]
        );
    }

    // STORY-224 AC6: filesystem/git-ref have no canonical lifecycle, so an
    // undeclared lifecycle stays empty (behaviour unchanged).
    #[test]
    fn effective_lifecycle_local_stores_stay_empty() {
        for store in [StoreBackend::Filesystem, StoreBackend::GitRef] {
            let td = TypeDef::test_fixture("s", store);
            assert!(td.effective_lifecycle().states.is_empty());
        }
    }

    // STORY-224 AC1: status membership for a github type accepts open/closed even
    // with no declared lifecycle.
    #[test]
    fn accepts_status_github_undeclared_accepts_open_closed() {
        let td = TypeDef::test_fixture("m", StoreBackend::GithubMilestones);
        assert!(td.accepts_status(&Status::new("open")));
        assert!(td.accepts_status(&Status::new("closed")));
        assert!(!td.accepts_status(&Status::new("draft")));
    }

    // Empty edges = unconstrained lifecycle: any move between declared states.
    #[test]
    fn lifecycle_with_no_edges_allows_any_transition() {
        let lc = Lifecycle {
            states: vec!["a".into(), "b".into(), "c".into()],
            edges: vec![],
        };
        assert!(lc.has_edge("a", "c"));
        assert!(lc.has_edge("c", "a"));
        // a target outside the declared states is still rejected.
        assert!(!lc.has_edge("a", "bogus"));
        let from_a = lc.targets_from("a");
        assert_eq!(from_a, vec!["b", "c"]);
        assert!(!from_a.contains(&"a"));
    }

    // AC1: a [[types.attributes]] block deserializes into TypeDef.attributes,
    // and all six kinds parse (note `string` -> AttrKind::Str).
    #[test]
    fn type_attributes_deserialize_all_kinds() {
        let toml_str = r#"
[[types]]
name = "story"
plural = "stories"
dir = "docs/stories"
prefix = "STORY"

[[types.attributes]]
name = "estimate"
kind = "int"

[[types.attributes]]
name = "weight"
kind = "float"

[[types.attributes]]
name = "owner"
kind = "string"
required = true

[[types.attributes]]
name = "priority"
kind = "enum"
values = ["low", "high"]

[[types.attributes]]
name = "due"
kind = "date"

[[types.attributes]]
name = "blocked"
kind = "bool"
"#;
        let config = Config::parse(&format!("{toml_str}{RELATIONSHIPS}")).unwrap();
        let attrs = &config.type_by_name("story").unwrap().attributes;
        assert_eq!(attrs.len(), 6);
        assert_eq!(attrs[0].name, "estimate");
        assert_eq!(attrs[0].kind, AttrKind::Int);
        assert_eq!(attrs[1].kind, AttrKind::Float);
        assert_eq!(attrs[2].kind, AttrKind::Str);
        assert!(attrs[2].required);
        assert_eq!(attrs[3].kind, AttrKind::Enum);
        assert_eq!(attrs[3].values, vec!["low".to_string(), "high".to_string()]);
        assert_eq!(attrs[4].kind, AttrKind::Date);
        assert_eq!(attrs[5].kind, AttrKind::Bool);
    }

    #[test]
    fn graph_config_defaults_when_absent() {
        let config = Config::parse(TYPES).unwrap();
        assert_eq!(config.ui.graph.columns, vec!["status", "related"]);
        assert_eq!(config.ui.graph.sort, "path");
    }

    #[test]
    fn graph_config_parses_columns_and_sort() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[tui.graph]
columns = ["status", "estimate", "related"]
sort = "estimate"
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        assert_eq!(
            config.ui.graph.columns,
            vec!["status", "estimate", "related"]
        );
        assert_eq!(config.ui.graph.sort, "estimate");
    }

    #[test]
    fn table_config_defaults_when_absent() {
        let config = Config::parse(TYPES).unwrap();
        assert_eq!(
            config.ui.table.columns,
            vec!["status", "tags", "assignee", "provenance"]
        );
    }

    #[test]
    fn table_config_parses_columns() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[tui.table]
columns = ["status", "priority"]
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        assert_eq!(config.ui.table.columns, vec!["status", "priority"]);
    }

    #[test]
    fn graph_config_partial_block_keeps_other_default() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[tui.graph]
sort = "owner"
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        // `columns` falls back to its default, `sort` is taken from the block.
        assert_eq!(config.ui.graph.columns, vec!["status", "related"]);
        assert_eq!(config.ui.graph.sort, "owner");
    }

    #[test]
    fn status_colors_parse_named_and_hex_values() {
        let toml_str = format!(
            "{TYPES}{}",
            r##"
[tui.status_colors]
draft = "magenta"
pending = "#336699"
"##
        );
        let config = Config::parse(&toml_str).unwrap();
        assert_eq!(
            config.ui.status_colors.get("draft").map(String::as_str),
            Some("magenta")
        );
        assert_eq!(
            config.ui.status_colors.get("pending").map(String::as_str),
            Some("#336699")
        );
    }

    #[test]
    fn status_colors_default_empty_when_absent() {
        let config = Config::parse(TYPES).unwrap();
        assert!(config.ui.status_colors.is_empty());
    }

    #[test]
    fn type_without_attributes_defaults_empty() {
        let config = Config::parse(TYPES).unwrap();
        assert!(config.type_by_name("rfc").unwrap().attributes.is_empty());
    }

    #[test]
    fn resolve_relationship_canonical_inverse_symmetric_and_unknown() {
        let toml_str = r#"
[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"

[[relationships]]
name = "tracks"
inverse = "tracked-by"

[[relationships]]
name = "related-to"
"#;
        let config = Config::parse(toml_str).unwrap();

        // Canonical name resolves, not flipped.
        assert_eq!(
            config.resolve_relationship("tracks").unwrap(),
            ("tracks".to_string(), false)
        );
        // Inverse keyword resolves to the canonical name, flipped.
        assert_eq!(
            config.resolve_relationship("tracked-by").unwrap(),
            ("tracks".to_string(), true)
        );
        // Symmetric relationship resolves, not flipped, and has no inverse.
        assert_eq!(
            config.resolve_relationship("related-to").unwrap(),
            ("related-to".to_string(), false)
        );
        assert_eq!(config.inverse_of("related-to"), None);
        assert_eq!(config.inverse_of("tracks"), Some("tracked-by"));
        // Unknown keyword errors, naming it.
        let err = config.resolve_relationship("frobs").unwrap_err();
        assert!(err.to_string().contains("frobs"));
    }

    #[test]
    fn web_config_parses_owner_repo_branch() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[web]
owner = "acme"
repo = "widgets"
branch = "main"
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        let web = config.web.unwrap();
        assert_eq!(web.owner.as_deref(), Some("acme"));
        assert_eq!(web.repo.as_deref(), Some("widgets"));
        assert_eq!(web.branch.as_deref(), Some("main"));
    }

    #[test]
    fn web_config_partial_table_leaves_others_none() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[web]
branch = "release"
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        let web = config.web.unwrap();
        assert!(web.owner.is_none());
        assert!(web.repo.is_none());
        assert_eq!(web.branch.as_deref(), Some("release"));
    }

    #[test]
    fn web_config_absent_is_none() {
        let config = Config::parse(TYPES).unwrap();
        assert!(config.web.is_none());
    }

    #[test]
    fn relationship_traversal_round_trips() {
        assert_eq!(
            serde_json::to_string(&Traversal::Chain).unwrap(),
            "\"chain\""
        );
        assert_eq!(
            serde_json::to_string(&Traversal::Related).unwrap(),
            "\"related\""
        );

        let toml_str = r#"
[[types]]
name = "rfc"
plural = "rfcs"
dir = "docs/rfcs"
prefix = "RFC"

[[relationships]]
name = "implements"
inverse = "implemented-by"
traversal = "chain"

[[relationships]]
name = "related-to"
traversal = "related"

[[relationships]]
name = "mentions"
"#;
        let config = Config::parse(toml_str).unwrap();
        assert_eq!(
            config.relationship_by_name("implements").unwrap().traversal,
            Some(Traversal::Chain)
        );
        assert_eq!(
            config.relationship_by_name("related-to").unwrap().traversal,
            Some(Traversal::Related)
        );
        assert_eq!(
            config.relationship_by_name("mentions").unwrap().traversal,
            None
        );

        let emitted = config.to_toml().unwrap();
        assert!(emitted.contains("traversal = \"chain\""), "{emitted}");
        assert!(emitted.contains("traversal = \"related\""), "{emitted}");
        // Only the two marked relationships emit the key; `mentions` (None) is
        // skipped, so `skip_serializing_if` genuinely omits absent traversal.
        assert_eq!(
            emitted.matches("traversal =").count(),
            2,
            "skip_serializing_if must omit absent traversal: {emitted}"
        );
    }

    #[test]
    fn github_label_returns_override_verbatim_when_set() {
        let mut td = TypeDef::test_fixture("story", StoreBackend::GithubIssues);
        td.label_override = Some("Ticket".to_string());

        assert_eq!(td.github_label(), "Ticket");
    }

    #[test]
    fn github_label_falls_back_to_type_label_when_unset() {
        let td = TypeDef::test_fixture("story", StoreBackend::GithubIssues);

        assert_eq!(td.github_label(), "lazyspec:story");
    }

    #[test]
    fn github_create_labels_native_type_without_tag_is_empty() {
        let mut td = TypeDef::test_fixture("story", StoreBackend::GithubIssues);
        td.github_issue_type = Some("Bug".to_string());
        td.github_issue_tag = None;

        assert!(td.github_create_labels().is_empty());
    }

    #[test]
    fn github_create_labels_native_type_with_tag_attaches_only_tag() {
        let mut td = TypeDef::test_fixture("story", StoreBackend::GithubIssues);
        td.github_issue_type = Some("Bug".to_string());
        td.github_issue_tag = Some("bug".to_string());

        assert_eq!(td.github_create_labels(), vec!["bug".to_string()]);
    }

    // A tag alone is a classification signal: fetch filters and matches on it
    // instead of the identity label, so create must attach it instead too.
    #[test]
    fn github_create_labels_tag_without_native_type_attaches_only_tag() {
        let mut td = TypeDef::test_fixture("story", StoreBackend::GithubIssues);
        td.github_issue_type = None;
        td.github_issue_tag = Some("bug".to_string());

        assert_eq!(td.github_create_labels(), vec!["bug".to_string()]);
    }

    #[test]
    fn github_create_labels_without_any_signal_uses_identity_label() {
        let mut td = TypeDef::test_fixture("story", StoreBackend::GithubIssues);
        td.github_issue_type = None;
        td.github_issue_tag = None;

        assert_eq!(
            td.github_create_labels(),
            vec!["lazyspec:story".to_string()]
        );
    }

    #[test]
    fn toml_github_label_key_parses_into_label_override() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[[types]]
name = "ticket"
plural = "tickets"
dir = "docs/tickets"
prefix = "TICKET"
github_label = "Ticket"
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        let td = config.type_by_name("ticket").unwrap();
        assert_eq!(td.label_override, Some("Ticket".to_string()));
    }

    #[test]
    fn toml_without_github_label_key_leaves_label_override_none() {
        let config = Config::parse(TYPES).unwrap();
        let td = config.type_by_name("rfc").unwrap();
        assert_eq!(td.label_override, None);
    }

    #[test]
    fn toml_clickup_custom_field_map_parses_and_round_trips() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[[types]]
name = "task"
plural = "tasks"
dir = "docs/tasks"
prefix = "TASK"
store = "clickup-tasks"
clickup_list_id = "list123"

[types.clickup_custom_field_map]
relations = "uuid-rel"
owner = "uuid-owner"
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        let td = config.type_by_name("task").unwrap();
        assert_eq!(td.clickup_field_id("relations"), Some("uuid-rel"));
        assert_eq!(td.clickup_field_id("owner"), Some("uuid-owner"));
        assert_eq!(td.clickup_field_name("uuid-rel"), Some("relations"));

        // The map survives the config_write round-trip (to_toml -> parse).
        let emitted = config.to_toml().unwrap();
        let reparsed = Config::parse(&emitted).unwrap();
        let td = reparsed.type_by_name("task").unwrap();
        assert_eq!(td.clickup_field_id("relations"), Some("uuid-rel"));
        assert_eq!(td.clickup_field_id("owner"), Some("uuid-owner"));
    }

    #[test]
    fn toml_without_clickup_custom_field_map_leaves_it_none() {
        let config = Config::parse(TYPES).unwrap();
        let td = config.type_by_name("rfc").unwrap();
        assert!(td.clickup_custom_field_map.is_none());
    }

    #[test]
    fn toml_clickup_task_type_parses_and_round_trips() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[[types]]
name = "task"
plural = "tasks"
dir = "docs/tasks"
prefix = "TASK"
store = "clickup-tasks"
clickup_list_id = "list123"
clickup_task_type = 1001
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        let td = config.type_by_name("task").unwrap();
        assert_eq!(td.clickup_task_type, Some(1001));

        // Survives the config_write round-trip (to_toml -> parse) and surfaces
        // in `config --json`.
        let emitted = config.to_toml().unwrap();
        let reparsed = Config::parse(&emitted).unwrap();
        let td = reparsed.type_by_name("task").unwrap();
        assert_eq!(td.clickup_task_type, Some(1001));
        let json = serde_json::to_value(td).unwrap();
        assert_eq!(json["clickup_task_type"], serde_json::json!(1001));
    }

    #[test]
    fn toml_without_clickup_task_type_leaves_it_none() {
        let config = Config::parse(TYPES).unwrap();
        let td = config.type_by_name("rfc").unwrap();
        assert_eq!(td.clickup_task_type, None);
        let json = serde_json::to_value(td).unwrap();
        assert_eq!(json["clickup_task_type"], serde_json::Value::Null);
    }

    #[test]
    fn toml_status_authority_parses_and_round_trips() {
        let toml_str = format!(
            "{}{RELATIONSHIPS}",
            r#"
[github]
repo = "owner/repo"

[[types]]
name = "bug"
plural = "bugs"
dir = "docs/bugs"
prefix = "BUG"
store = "github-issues"
status_authority = "PROJECT-7"
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        let td = config.type_by_name("bug").unwrap();
        assert_eq!(td.status_authority.as_deref(), Some("PROJECT-7"));

        // `to_toml` does not emit `[github]` (the field is `serde(skip)`), so the
        // section is restored for the strict reparse.
        let emitted = config.to_toml().unwrap();
        let reparsed =
            Config::parse(&format!("{emitted}\n[github]\nrepo = \"owner/repo\"\n")).unwrap();
        let td = reparsed.type_by_name("bug").unwrap();
        assert_eq!(td.status_authority.as_deref(), Some("PROJECT-7"));
        let json = serde_json::to_value(td).unwrap();
        assert_eq!(json["status_authority"], serde_json::json!("PROJECT-7"));
    }

    #[test]
    fn toml_without_status_authority_leaves_it_none() {
        let config = Config::parse(TYPES).unwrap();
        let td = config.type_by_name("rfc").unwrap();
        assert_eq!(td.status_authority, None);
        let json = serde_json::to_value(td).unwrap();
        assert_eq!(json["status_authority"], serde_json::Value::Null);
    }

    #[test]
    fn clickup_task_type_on_non_clickup_store_is_rejected() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[[types]]
name = "task"
plural = "tasks"
dir = "docs/tasks"
prefix = "TASK"
clickup_task_type = 1001
"#
        );
        let err = Config::parse(&toml_str).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("clickup_task_type"), "got: {msg}");
        assert!(msg.contains("clickup-tasks"), "got: {msg}");
    }

    #[test]
    fn toml_github_issue_tag_and_type_keys_parse_into_type_def() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[[types]]
name = "ticket"
plural = "tickets"
dir = "docs/tickets"
prefix = "TICKET"
github_issue_tag = "Bug"
github_issue_type = "Bug"
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        let td = config.type_by_name("ticket").unwrap();
        assert_eq!(td.github_issue_tag, Some("Bug".to_string()));
        assert_eq!(td.github_issue_type, Some("Bug".to_string()));
    }

    #[test]
    fn toml_without_github_issue_tag_and_type_keys_leaves_both_none() {
        let config = Config::parse(TYPES).unwrap();
        let td = config.type_by_name("rfc").unwrap();
        assert_eq!(td.github_issue_tag, None);
        assert_eq!(td.github_issue_type, None);
    }

    #[test]
    fn type_def_json_surfaces_github_issue_tag_and_type_as_null_when_absent() {
        let config = Config::parse(TYPES).unwrap();
        let td = config.type_by_name("rfc").unwrap();
        let json = serde_json::to_value(td).unwrap();
        assert_eq!(json["github_issue_tag"], serde_json::Value::Null);
        assert_eq!(json["github_issue_type"], serde_json::Value::Null);
    }

    #[test]
    fn type_def_json_surfaces_github_issue_tag_and_type_when_set() {
        let toml_str = format!(
            "{TYPES}{}",
            r#"
[[types]]
name = "ticket"
plural = "tickets"
dir = "docs/tickets"
prefix = "TICKET"
github_issue_tag = "Bug"
github_issue_type = "Bug"
"#
        );
        let config = Config::parse(&toml_str).unwrap();
        let td = config.type_by_name("ticket").unwrap();
        let json = serde_json::to_value(td).unwrap();
        assert_eq!(
            json["github_issue_tag"],
            serde_json::Value::String("Bug".to_string())
        );
        assert_eq!(
            json["github_issue_type"],
            serde_json::Value::String("Bug".to_string())
        );
    }

    // Fix 3 (code review of STORY-284): `Config::parse` is what every mutator
    // (`config add-type`, `set-edge`, `fix --config`, the TUI settings save)
    // calls on the raw bytes it read, so this message reaches an end user
    // directly. It must say what to do (edit the extended config) without
    // naming an internal Rust API the user cannot call.
    #[test]
    fn parse_refuses_extends_naming_the_extended_location_not_an_internal_api() {
        let err = Config::parse("extends = \"../shared\"\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("extends"), "should name extends, got: {err}");
        assert!(
            !err.contains("Config::load"),
            "should not name the internal API, got: {err}"
        );
        assert!(
            err.contains("extended location") || err.contains("extended config"),
            "should point the reader at the extended location, got: {err}"
        );
    }

    // ITERATION-443: `extends` pointing at a clone URL clones under the local
    // `.lazyspec/cache/config/` through `GitRefOps` rather than a real `git`
    // process, so these tests stay in-process and fast (DICTUM-002).
    mod extends_url {
        use super::*;
        use crate::engine::fs::FileSystem;
        use crate::engine::git_ref::test_support::MockGitRefClient;
        use std::collections::HashMap as StdHashMap;
        use std::path::PathBuf;
        use std::sync::Mutex;

        /// An in-memory [`crate::engine::fs::FileSystem`], mirroring
        /// `store.rs`'s test fake: a file and its parent directory are
        /// tracked independently, so a test can assert "the clone dir does
        /// not exist yet" while still handing `Config::parse` the bytes a
        /// real `git clone` would have written there.
        struct InMemoryFileSystem {
            files: Mutex<StdHashMap<PathBuf, String>>,
            dirs: Mutex<Vec<PathBuf>>,
        }

        impl InMemoryFileSystem {
            fn new() -> Self {
                Self {
                    files: Mutex::new(StdHashMap::new()),
                    dirs: Mutex::new(Vec::new()),
                }
            }

            fn add_file(&self, path: impl Into<PathBuf>, content: &str) {
                self.files
                    .lock()
                    .unwrap()
                    .insert(path.into(), content.to_string());
            }

            fn add_dir(&self, path: impl Into<PathBuf>) {
                self.dirs.lock().unwrap().push(path.into());
            }
        }

        impl crate::engine::fs::FileSystem for InMemoryFileSystem {
            fn read_to_string(&self, path: &std::path::Path) -> Result<String> {
                self.files
                    .lock()
                    .unwrap()
                    .get(path)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("file not found: {}", path.display()))
            }

            fn write(&self, path: &std::path::Path, contents: &str) -> Result<()> {
                self.files
                    .lock()
                    .unwrap()
                    .insert(path.to_path_buf(), contents.to_string());
                Ok(())
            }

            fn rename(&self, _from: &std::path::Path, _to: &std::path::Path) -> Result<()> {
                unimplemented!("rename not needed for extends tests")
            }

            fn read_dir(&self, _path: &std::path::Path) -> Result<Vec<PathBuf>> {
                Ok(vec![])
            }

            fn exists(&self, path: &std::path::Path) -> bool {
                let files = self.files.lock().unwrap();
                let dirs = self.dirs.lock().unwrap();
                files.contains_key(path) || dirs.contains(&path.to_path_buf())
            }

            fn create_dir_all(&self, path: &std::path::Path) -> Result<()> {
                self.dirs.lock().unwrap().push(path.to_path_buf());
                Ok(())
            }

            fn is_dir(&self, path: &std::path::Path) -> bool {
                self.dirs.lock().unwrap().contains(&path.to_path_buf())
            }
        }

        fn clone_calls(mock: &MockGitRefClient) -> Vec<String> {
            mock.call_log()
                .borrow()
                .iter()
                .filter(|c| c.starts_with("clone_repo:"))
                .cloned()
                .collect()
        }

        #[test]
        fn load_with_git_clones_a_url_extends_under_the_local_cache() {
            let fs = InMemoryFileSystem::new();
            let root = PathBuf::from("/fake/root");
            let clone_root = root.join(".lazyspec/cache/config");

            fs.add_file(
                root.join(".lazyspec.toml"),
                "extends = \"https://h/r.git#next\"\n",
            );
            // Stands in for what a real `git clone` would have written; the
            // clone *directory* is deliberately not added, so `fs.exists` on
            // it still reads false and the mock's `clone_repo` gets called.
            fs.add_file(clone_root.join(".lazyspec.toml"), TYPES);
            let mock = MockGitRefClient::new();

            let config = Config::load_with_git(&root, &fs, &mock).unwrap();

            assert_eq!(
                clone_calls(&mock),
                vec![format!(
                    "clone_repo:https://h/r.git:next:{}",
                    clone_root.display()
                )]
            );
            assert_eq!(config.extends.as_ref().unwrap().root, clone_root);
            let gitignore = fs
                .read_to_string(&root.join(".lazyspec/.gitignore"))
                .unwrap();
            assert!(
                gitignore.lines().any(|l| l.trim() == "cache/"),
                "got: {gitignore}"
            );
        }

        #[test]
        fn load_with_git_reuses_an_existing_clone_without_touching_the_network() {
            let fs = InMemoryFileSystem::new();
            let root = PathBuf::from("/fake/root");
            let clone_root = root.join(".lazyspec/cache/config");

            fs.add_file(
                root.join(".lazyspec.toml"),
                "extends = \"https://h/r.git#next\"\n",
            );
            fs.add_dir(clone_root.clone());
            fs.add_file(clone_root.join(".lazyspec.toml"), TYPES);
            let mock = MockGitRefClient::new();

            Config::load_with_git(&root, &fs, &mock).unwrap();

            assert!(
                clone_calls(&mock).is_empty(),
                "an existing clone must not be cloned again"
            );
        }

        #[test]
        fn load_with_git_failed_clone_names_the_url_and_branch() {
            let fs = InMemoryFileSystem::new();
            let root = PathBuf::from("/fake/root");

            fs.add_file(
                root.join(".lazyspec.toml"),
                "extends = \"https://h/r.git#next\"\n",
            );
            let mock = MockGitRefClient::new()
                .with_clone_result(Err(anyhow::anyhow!("could not read from remote")));

            let err = Config::load_with_git(&root, &fs, &mock).unwrap_err();
            let message = err.to_string();
            assert!(message.contains("https://h/r.git"), "got: {message}");
            assert!(message.contains("next"), "got: {message}");
        }

        // Fix 4 (code review of STORY-284): only a cache-backed or `git` type
        // named `config` collides with the config clone under
        // `.lazyspec/cache/config` (`doc_root`); a `filesystem` type named
        // `config` resolves to its own `dir` and never touches the cache.
        #[test]
        fn url_extends_loads_fine_beside_a_filesystem_type_named_config() {
            let fs = InMemoryFileSystem::new();
            let root = PathBuf::from("/fake/root");
            let clone_root = root.join(".lazyspec/cache/config");

            fs.add_file(
                root.join(".lazyspec.toml"),
                "extends = \"https://h/r.git\"\n",
            );
            fs.add_file(
                clone_root.join(".lazyspec.toml"),
                r#"
[[types]]
name = "config"
plural = "configs"
dir = "docs/configs"
prefix = "CONFIG"

[[relationships]]
name = "related-to"
"#,
            );
            let mock = MockGitRefClient::new();

            let config = Config::load_with_git(&root, &fs, &mock).unwrap();
            assert!(config.type_by_name("config").is_some());
        }

        #[test]
        fn url_extends_refuses_a_git_type_named_config() {
            let fs = InMemoryFileSystem::new();
            let root = PathBuf::from("/fake/root");
            let clone_root = root.join(".lazyspec/cache/config");

            fs.add_file(
                root.join(".lazyspec.toml"),
                "extends = \"https://h/r.git\"\n",
            );
            fs.add_file(
                clone_root.join(".lazyspec.toml"),
                r#"
[[types]]
name = "config"
plural = "configs"
dir = "docs/configs"
prefix = "CONFIG"
store = "git"
remote = "https://h/other.git"

[[relationships]]
name = "related-to"
"#,
            );
            let mock = MockGitRefClient::new();

            let err = Config::load_with_git(&root, &fs, &mock).unwrap_err();
            let message = err.to_string();
            assert!(message.contains("config"), "got: {message}");
        }
    }
}
