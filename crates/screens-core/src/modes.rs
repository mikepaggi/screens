//! Token collections and their modes: light and dark, compact and comfortable.
//!
//! They are read from a DTCG Resolver Module (2025.10) file as it stands: a
//! collection is a *modifier*, a mode one of its *contexts*. Everything that
//! draws or checks a screen asks for the tokens of one combination (a mode for
//! every collection) through [`Project::tokens_in`]. Within a combination,
//! layers merge in `resolutionOrder` first and aliases resolve after, so an
//! alias follows the modes in use.

use crate::breakpoints::{self, Breakpoint, system_breakpoints};
use crate::diagnostic::Diagnostic;
use crate::model::{Modes, Screen, token_ref};
use crate::project::Project;
use crate::tokens::{Token, TokenError, TokenSet};
use serde::Serialize;
use serde_json::{Map, Value as Json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component as PathPart, Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const RESOLVER_SUFFIX: &str = ".resolver.json";
/// The only version of the resolver module there is.
const VERSION: &str = "2025.10";

/// One thing the design system varies, with the choices it has.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Collection {
    /// Name used as the key in `modes`, e.g. `color-mode`.
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// In the order of the file.
    pub modes: Vec<String>,
    pub default: String,
    /// Picked by the frame's width, not set: the collection named like the
    /// breakpoint group.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub by_width: bool,
}

/// One entry of `resolutionOrder`.
#[derive(Clone, Debug, PartialEq)]
enum Layer {
    Set(TokenSet),
    /// The index of the collection, and the tokens of each of its modes.
    Collection(usize, Vec<TokenSet>),
}

/// The mode of each collection, by index, in the order of the collections.
type Combination = Vec<usize>;
type Cache = Arc<Mutex<HashMap<Combination, Arc<TokenSet>>>>;

/// The collections of a project. Empty for one without a resolver file.
#[derive(Clone, Debug, Default)]
pub struct ModeSystem {
    /// The resolver file, relative to the project root.
    pub file: Option<String>,
    /// The resolver file's own name and description of the design system.
    pub name: Option<String>,
    pub description: Option<String>,
    /// The token files in use, relative to the project root, with a resolver
    /// file or without.
    pub sources: Vec<String>,
    /// In resolution order: where two change one token, the later one wins.
    pub collections: Vec<Collection>,
    layers: Vec<Layer>,
    /// Combinations merged so far. Shared by copies of the project, until one
    /// of them changes a token.
    merged: Cache,
}

/// Whether they give the same tokens. What has been merged so far is left out.
impl PartialEq for ModeSystem {
    fn eq(&self, other: &Self) -> bool {
        self.collections == other.collections && self.layers == other.layers
    }
}

impl ModeSystem {
    pub fn collection(&self, name: &str) -> Option<&Collection> {
        self.collections.iter().find(|c| c.name == name)
    }

    /// The mode every collection has when nothing sets one.
    pub fn defaults(&self) -> Modes {
        let pair = |c: &Collection| (c.name.clone(), c.default.clone());
        self.collections.iter().map(pair).collect()
    }

    /// The collections that modes can be set for.
    pub fn settable(&self) -> impl Iterator<Item = &Collection> {
        self.collections.iter().filter(|c| !c.by_width)
    }

    fn combination(&self, modes: &Modes) -> Combination {
        let index = |c: &Collection| {
            let named = modes.get(&c.name);
            named
                .and_then(|m| c.modes.iter().position(|x| x == m))
                .or_else(|| c.modes.iter().position(|x| *x == c.default))
                .unwrap_or(0)
        };
        self.collections.iter().map(index).collect()
    }

    pub(crate) fn default_tokens(&self) -> Arc<TokenSet> {
        self.tokens(&Modes::new())
    }

    fn tokens(&self, modes: &Modes) -> Arc<TokenSet> {
        let combination = self.combination(modes);
        let mut merged = self.merged.lock().expect("merging does not panic");
        merged
            .entry(combination)
            .or_insert_with_key(|combination| {
                let mut out = TokenSet::default();
                for layer in &self.layers {
                    match layer {
                        Layer::Set(tokens) => out.overlay(tokens),
                        Layer::Collection(i, modes) => out.overlay(&modes[combination[*i]]),
                    }
                }
                Arc::new(out)
            })
            .clone()
    }

    /// Adds a token to the set `token.file` is in, for every mode.
    pub(crate) fn insert(&mut self, token: &Token) {
        let holds = |l: &Layer| matches!(l, Layer::Set(s) if s.tokens.values().any(|t| t.file == token.file));
        let i = self
            .layers
            .iter()
            .position(holds)
            // The project's own tokens come after its library's.
            .or_else(|| self.layers.iter().rposition(|l| matches!(l, Layer::Set(_))));
        if let Some(Layer::Set(set)) = i.map(|i| &mut self.layers[i]) {
            set.tokens.insert(token.path.clone(), token.clone());
        }
        // Other copies of the project keep theirs.
        self.merged = Cache::default();
    }

    /// Puts a library's tokens under everything else.
    pub(crate) fn put_under(&mut self, tokens: TokenSet) {
        self.layers.insert(0, Layer::Set(tokens));
        self.merged = Cache::default();
    }

    /// Puts the project's own tokens over everything else, in every mode.
    pub(crate) fn put_over(&mut self, tokens: TokenSet) {
        self.layers.push(Layer::Set(tokens));
        self.merged = Cache::default();
    }

    /// Changes the tokens of every set and mode.
    pub(crate) fn each_set(&mut self, mut change: impl FnMut(&mut TokenSet)) {
        for layer in &mut self.layers {
            match layer {
                Layer::Set(set) => change(set),
                Layer::Collection(_, modes) => modes.iter_mut().for_each(&mut change),
            }
        }
        self.merged = Cache::default();
    }

    /// Tokens that apply in every mode, which is where new ones belong.
    pub(crate) fn set_tokens(&self) -> impl Iterator<Item = &Token> {
        self.layers
            .iter()
            .filter_map(|l| match l {
                Layer::Set(s) => Some(s.tokens.values()),
                Layer::Collection(..) => None,
            })
            .flatten()
    }

    /// The modes, by collection, that give `path` a value of their own.
    pub fn changed_by(&self, path: &str) -> BTreeMap<&str, Vec<&str>> {
        let mut out = BTreeMap::new();
        for layer in &self.layers {
            if let Layer::Collection(i, modes) = layer {
                let c = &self.collections[*i];
                let names: Vec<&str> = modes
                    .iter()
                    .zip(&c.modes)
                    .filter(|(tokens, _)| tokens.get(path).is_some())
                    .map(|(_, name)| name.as_str())
                    .collect();
                if !names.is_empty() {
                    out.insert(c.name.as_str(), names);
                }
            }
        }
        out
    }

    /// The value a mode itself gives a token, if it changes it.
    pub fn value_in(&self, path: &str, collection: &str, mode: &str) -> Option<&Token> {
        self.layers.iter().rev().find_map(|l| match l {
            Layer::Collection(i, modes) if self.collections[*i].name == collection => {
                let i = self.collections[*i].modes.iter().position(|m| m == mode)?;
                modes[i].get(path)
            }
            _ => None,
        })
    }

    /// Why `mode` can't be set for `collection`, if it can't.
    pub fn problem(&self, collection: &str, mode: &str) -> Option<(&'static str, String)> {
        let Some(c) = self.collection(collection) else {
            let known: Vec<&str> = self.settable().map(|c| c.name.as_str()).collect();
            let hint = if known.is_empty() {
                "the design system has no collections".to_owned()
            } else {
                format!("the design system has {}", known.join(", "))
            };
            return Some((
                "unknown-collection",
                format!("collection `{collection}` does not exist; {hint}"),
            ));
        };
        if c.by_width {
            return Some((
                "bad-value",
                format!("`{collection}` is picked by the frame's width and can't be set"),
            ));
        }
        (!c.modes.iter().any(|m| m == mode)).then(|| {
            (
                "unknown-mode",
                format!(
                    "`{collection}` has no mode `{mode}`; it has {}",
                    c.modes.join(", ")
                ),
            )
        })
    }

    /// Modes as a person or agent typed them, with the names as the design
    /// system spells them, or what is wrong. DTCG asks for names to match
    /// whatever their case.
    pub fn named(&self, modes: &Modes) -> Result<Modes, String> {
        let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
        let mut out = Modes::new();
        for (collection, mode) in modes {
            let c = self
                .collection(collection)
                .or_else(|| self.collections.iter().find(|c| same(&c.name, collection)));
            let name = c.map_or(collection, |c| &c.name);
            let found = c.and_then(|c| {
                let exact = c.modes.iter().find(|m| *m == mode);
                exact.or_else(|| c.modes.iter().find(|m| same(m, mode)))
            });
            let mode = found.unwrap_or(mode);
            if let Some((_, message)) = self.problem(name, mode) {
                return Err(message);
            }
            out.insert(name.clone(), mode.clone());
        }
        Ok(out)
    }

    /// The combinations to check for a combination in use: each collection's
    /// other modes, one collection at a time. Linear in the number of modes,
    /// where every combination would multiply.
    pub fn variations(&self) -> Vec<(&Collection, &str)> {
        // The modes of a collection picked by width are checked at each width.
        self.settable()
            .flat_map(|c| c.modes.iter().map(move |m| (c, m.as_str())))
            .collect()
    }
}

/// The modes a screen uses: the defaults, then the breakpoint collection by
/// width, then the screen's own.
pub(crate) fn screen_modes(
    project: &Project,
    screen: &Screen,
    breakpoint: Option<&Breakpoint>,
) -> Modes {
    let system = &project.modes;
    if system.collections.is_empty() {
        return Modes::new();
    }
    let mut out = system.defaults();
    if let Some(c) = system.collections.iter().find(|c| c.by_width) {
        let (all, _) = system_breakpoints(project);
        let widest = all.iter().filter(|b| c.modes.contains(&b.name)).rfind(|b| {
            b.min_width <= screen.width
                || Some(b.name.as_str()) == breakpoint.map(|b| b.name.as_str())
        });
        if let Some(b) = widest {
            out.insert(c.name.clone(), b.name.clone());
        }
    }
    apply(system, &mut out, &screen.modes);
    out
}

/// Puts `modes` over `out`, leaving out what the design system does not have.
pub(crate) fn apply(system: &ModeSystem, out: &mut Modes, modes: &Modes) {
    for (collection, mode) in modes {
        if system.problem(collection, mode).is_none() {
            out.insert(collection.clone(), mode.clone());
        }
    }
}

impl Project {
    /// The tokens as they are in `modes`. Collections left out, or set to
    /// something they don't have, use their default.
    pub fn tokens_in(&self, modes: &Modes) -> Arc<TokenSet> {
        if self.modes.collections.is_empty() {
            self.tokens.clone()
        } else {
            self.modes.tokens(modes)
        }
    }

    /// Every token as each file has it, so once for each mode that changes it.
    pub(crate) fn every_token(&self) -> impl Iterator<Item = &Token> {
        self.modes.every_token(&self.tokens)
    }
}

impl ModeSystem {
    /// See [`Project::every_token`]. `tokens` are the ones in the default modes.
    pub(crate) fn every_token<'a>(
        &'a self,
        tokens: &'a TokenSet,
    ) -> impl Iterator<Item = &'a Token> {
        let sets = self.layers.iter().flat_map(|layer| match layer {
            Layer::Set(set) => std::slice::from_ref(set),
            Layer::Collection(_, modes) => modes.as_slice(),
        });
        // Without a resolver file there are no layers.
        let flat = self.layers.is_empty().then_some(tokens);
        sets.chain(flat).flat_map(|set| set.tokens.values())
    }
}

// MARK: Reading the resolver file

/// Every file a resolver file refers to, as written: relative to it.
pub fn referenced_files(resolver: &Json) -> Vec<String> {
    fn go(v: &Json, out: &mut Vec<String>) {
        match v {
            Json::Array(items) => items.iter().for_each(|v| go(v, out)),
            Json::Object(o) => {
                if let Some(file) = o.get("$ref").and_then(Json::as_str) {
                    let file = file.split('#').next().unwrap_or_default();
                    if !file.is_empty() && !file.contains("://") {
                        out.push(file.to_owned());
                    }
                }
                o.values().for_each(|v| go(v, out));
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    go(resolver, &mut out);
    out
}

/// `a/b/../c` → `a/c`, so one file has one path however it is referred to.
pub fn tidy(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            PathPart::CurDir => {}
            PathPart::ParentDir
                if matches!(out.components().next_back(), Some(PathPart::Normal(_))) =>
            {
                out.pop();
            }
            p => out.push(p),
        }
    }
    out
}

struct Reader {
    docs: HashMap<PathBuf, Json>,
    /// References being followed, to catch one that leads back to itself.
    following: Vec<(PathBuf, String)>,
    /// Token files read.
    files: BTreeSet<PathBuf>,
}

/// A resolver file that could be read.
pub(crate) struct Loaded {
    pub system: ModeSystem,
    /// The token files it uses.
    pub files: BTreeSet<PathBuf>,
    /// Things in it that have no effect.
    pub unused: Vec<String>,
}

/// Reads a resolver file. `group` is the token group that holds breakpoints.
/// On an error nothing is returned, as half a design system would draw
/// something nobody chose.
pub(crate) fn load(path: &Path, group: &str) -> Result<Loaded, Vec<String>> {
    load_with(path, group, HashMap::new())
}

/// The tokens that a mode gives a value, not counting what `file` has.
pub(crate) fn changed_without(
    project: &Project,
    collection: &str,
    mode: &str,
    file: &Path,
) -> BTreeSet<String> {
    let resolver = project.modes.file.as_ref();
    let empty = HashMap::from([(tidy(file), Json::Object(Map::new()))]);
    let loaded = resolver.and_then(|r| {
        let path = project.root.join(r);
        load_with(&path, breakpoints::group(project), empty).ok()
    });
    let Some(system) = loaded.map(|l| l.system) else {
        return BTreeSet::new();
    };
    let of_mode = system.layers.iter().find_map(|layer| {
        let Layer::Collection(i, modes) = layer else {
            return None;
        };
        let c = Some(&system.collections[*i]).filter(|c| c.name == collection)?;
        modes.get(c.modes.iter().position(|m| m == mode)?)
    });
    of_mode.map_or_else(BTreeSet::new, |set| set.tokens.keys().cloned().collect())
}

/// Like [`load`], with the content of some files given.
fn load_with(
    path: &Path,
    group: &str,
    docs: HashMap<PathBuf, Json>,
) -> Result<Loaded, Vec<String>> {
    let path = tidy(path);
    let mut reader = Reader {
        docs,
        following: Vec::new(),
        files: BTreeSet::new(),
    };
    let doc = reader.doc(&path).map_err(|e| vec![e])?;
    let mut problems = Vec::new();
    if doc.get("version").and_then(Json::as_str) != Some(VERSION) {
        problems.push(format!("`version` must be \"{VERSION}\""));
    }
    let empty = Vec::new();
    let order = doc.get("resolutionOrder").and_then(Json::as_array);
    if order.is_none() {
        problems.push("`resolutionOrder` must be a list".into());
    }
    let words = |key: &str| {
        let text = doc.get(key).and_then(Json::as_str).map(str::trim);
        text.filter(|t| !t.is_empty()).map(str::to_owned)
    };
    let mut system = ModeSystem {
        name: words("name"),
        description: words("description"),
        ..ModeSystem::default()
    };
    let mut names = BTreeSet::new();
    for (i, entry) in order.unwrap_or(&empty).iter().enumerate() {
        let at = format!("resolutionOrder[{i}]");
        if let Err(e) = reader.entry(&path, &doc, entry, &at, group, &mut names, &mut system) {
            problems.push(e);
        }
    }
    let used: BTreeSet<&str> = system.collections.iter().map(|c| c.name.as_str()).collect();
    let declared = doc.get("modifiers").and_then(Json::as_object);
    let unused = declared
        .into_iter()
        .flat_map(Map::keys)
        .filter(|name| !used.contains(name.as_str()))
        .map(|name| format!("modifier `{name}` is not in `resolutionOrder`, so it has no effect"))
        .collect();
    if !problems.is_empty() {
        return Err(problems);
    }
    Ok(Loaded {
        system,
        files: reader.files,
        unused,
    })
}

impl Reader {
    fn doc(&mut self, path: &Path) -> Result<Json, String> {
        if let Some(doc) = self.docs.get(path) {
            return Ok(doc.clone());
        }
        let shown = path.file_name().unwrap_or_default().to_string_lossy();
        let text = std::fs::read_to_string(path).map_err(|e| format!("{shown}: {e}"))?;
        let doc: Json = serde_json::from_str(&text).map_err(|e| format!("{shown}: {e}"))?;
        self.docs.insert(path.to_path_buf(), doc.clone());
        Ok(doc)
    }

    #[allow(clippy::too_many_arguments)]
    fn entry(
        &mut self,
        path: &Path,
        doc: &Json,
        entry: &Json,
        at: &str,
        group: &str,
        names: &mut BTreeSet<(bool, String)>,
        system: &mut ModeSystem,
    ) -> Result<(), String> {
        let reference = entry.get("$ref").and_then(Json::as_str);
        let (name, is_set, value) = match reference {
            Some(r) => {
                let (is_set, name) = if let Some(n) = r.strip_prefix("#/sets/") {
                    (true, n)
                } else if let Some(n) = r.strip_prefix("#/modifiers/") {
                    (false, n)
                } else {
                    return Err(format!(
                        "{at}: `{r}` must be `#/sets/<name>` or `#/modifiers/<name>`"
                    ));
                };
                let value = pointer(doc, &r[1..]).ok_or(format!("{at}: `{r}` does not exist"))?;
                (unescape(name), is_set, with_siblings(value, entry))
            }
            None => {
                let name = entry.get("name").and_then(Json::as_str);
                let name = name.ok_or(format!("{at}: needs a `$ref`, or a `name` and `type`"))?;
                let is_set = match entry.get("type").and_then(Json::as_str) {
                    Some("set") => true,
                    Some("modifier") => false,
                    _ => return Err(format!("{at}: `type` must be \"set\" or \"modifier\"")),
                };
                (name.to_owned(), is_set, entry.clone())
            }
        };
        if !names.insert((is_set, name.clone())) {
            return Err(format!("{at}: `{name}` is listed twice"));
        }
        if is_set {
            let at = format!("set `{name}`");
            let tokens = self.sources(path, value.get("sources"), &at)?;
            system.layers.push(Layer::Set(tokens));
            return Ok(());
        }
        let at = format!("modifier `{name}`");
        let contexts = value
            .get("contexts")
            .and_then(Json::as_object)
            .filter(|c| !c.is_empty())
            .ok_or(format!("{at}: `contexts` must list at least one mode"))?;
        let modes: Vec<String> = contexts.keys().cloned().collect();
        let default = value.get("default").and_then(Json::as_str).ok_or(format!(
            "{at}: needs a `default`, the mode a screen shows when it sets none"
        ))?;
        if !contexts.contains_key(default) {
            return Err(format!("{at}: default `{default}` is not one of its modes"));
        }
        let mut tokens = Vec::new();
        for (mode, sources) in contexts {
            tokens.push(self.sources(path, Some(sources), &format!("{at}, mode `{mode}`"))?);
        }
        system
            .layers
            .push(Layer::Collection(system.collections.len(), tokens));
        system.collections.push(Collection {
            by_width: name == group,
            name,
            description: value
                .get("description")
                .and_then(Json::as_str)
                .map(str::to_owned),
            modes,
            default: default.to_owned(),
        });
        Ok(())
    }

    /// Merges a list of sources; later ones win.
    fn sources(&mut self, path: &Path, list: Option<&Json>, at: &str) -> Result<TokenSet, String> {
        let list = list
            .and_then(Json::as_array)
            .ok_or(format!("{at}: needs a list of sources"))?;
        let mut out = TokenSet::default();
        for source in list {
            let tokens = self.source(path, source, at)?;
            out.overlay(&tokens);
        }
        Ok(out)
    }

    fn source(&mut self, path: &Path, source: &Json, at: &str) -> Result<TokenSet, String> {
        if !source.is_object() {
            return Err(format!("{at}: a source must be an object"));
        }
        let Some(reference) = source.get("$ref").and_then(Json::as_str) else {
            return tokens(source, path, at);
        };
        if reference.contains("://") {
            return Err(format!(
                "{at}: `{reference}` is remote; keep token files in the repo"
            ));
        }
        let (file, fragment) = reference.split_once('#').unwrap_or((reference, ""));
        let target = if file.is_empty() {
            path.to_path_buf()
        } else {
            tidy(&path.parent().unwrap_or(Path::new("")).join(file))
        };
        if fragment.starts_with("/modifiers/") || fragment.starts_with("/resolutionOrder") {
            return Err(format!("{at}: `{reference}` must not refer to a modifier"));
        }
        let here = (target.clone(), fragment.to_owned());
        if self.following.contains(&here) {
            return Err(format!("{at}: `{reference}` refers back to itself"));
        }
        let doc = self.doc(&target).map_err(|e| format!("{at}: {e}"))?;
        if !file.is_empty() {
            self.files.insert(target.clone());
        }
        let found = pointer(&doc, fragment).ok_or(format!("{at}: `{reference}` does not exist"))?;
        let value = with_siblings(found, source);
        if !fragment.starts_with("/sets/") {
            return tokens(&value, &target, at);
        }
        self.following.push(here);
        let out = self.sources(&target, value.get("sources"), at);
        self.following.pop();
        out
    }
}

fn tokens(doc: &Json, file: &Path, at: &str) -> Result<TokenSet, String> {
    let mut out = TokenSet::default();
    match out.add_document(doc, file) {
        Ok(_) => Ok(out),
        Err(e) => Err(format!("{at}: {e}")),
    }
}

/// Looks up a JSON pointer (RFC 6901). An empty one is the whole document.
fn pointer<'a>(doc: &'a Json, pointer: &str) -> Option<&'a Json> {
    doc.pointer(pointer)
}

fn unescape(name: &str) -> String {
    name.replace("~1", "/").replace("~0", "~")
}

/// What is written beside a `$ref` replaces the same key of what it refers to.
fn with_siblings(target: &Json, reference: &Json) -> Json {
    let mut out = target.clone();
    if let (Some(out), Some(own)) = (out.as_object_mut(), reference.as_object()) {
        for (k, v) in own.iter().filter(|(k, _)| *k != "$ref") {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

// MARK: Checking the tokens

/// Problems with the collections themselves: tokens some modes lack, ones that
/// change type, and aliases that break, with the mode each shows up in.
/// Nothing is checked in a project without a resolver.
pub fn check(project: &Project) -> Vec<Diagnostic> {
    let system = &project.modes;
    let Some(resolver) = &system.file else {
        return Vec::new();
    };
    let mut diags = Vec::new();
    let rel = |file: &Path| {
        let root = tidy(&project.root);
        crate::project::rel(&root, file)
    };
    let group = breakpoints::group(project);

    // The type and scopes each token has where it is first defined.
    let mut kinds: HashMap<&str, &str> = HashMap::new();
    let mut scopes: HashMap<&str, Option<&Vec<String>>> = HashMap::new();
    for layer in &system.layers {
        let sets: Vec<(Option<(&Collection, &str)>, &TokenSet)> = match layer {
            Layer::Set(s) => vec![(None, s)],
            Layer::Collection(i, modes) => {
                let c = &system.collections[*i];
                let name = |m: usize| Some((c, c.modes[m].as_str()));
                modes
                    .iter()
                    .enumerate()
                    .map(|(m, s)| (name(m), s))
                    .collect()
            }
        };
        for (mode, set) in sets {
            for (path, token) in &set.tokens {
                let first = *scopes.entry(path).or_insert(token.scopes.as_ref());
                if let Some((c, m)) = mode
                    && token.scopes.is_some()
                    && first != token.scopes.as_ref()
                {
                    let had =
                        first.map_or("no scopes".to_owned(), |s| format!("[{}]", s.join(", ")));
                    diags.push(
                        Diagnostic::warning(
                            "mode-scope",
                            format!("token `{path}` keeps {had}: a mode can't change its scopes"),
                        )
                        .in_file(rel(&token.file))
                        .in_mode(&c.name, m),
                    );
                }
                let Some(kind) = token.kind.as_deref() else {
                    continue;
                };
                let first = *kinds.entry(path).or_insert(kind);
                if let Some((c, m)) = mode
                    && first != kind
                {
                    diags.push(
                        Diagnostic::error(
                            "mode-type",
                            format!("token `{path}` is a {first} and can't become a {kind}"),
                        )
                        .in_file(rel(&token.file))
                        .in_mode(&c.name, m),
                    );
                }
            }
        }
    }

    for (layer, at) in system.layers.iter().zip(0..) {
        let Layer::Collection(i, modes) = layer else {
            continue;
        };
        let c = &system.collections[*i];
        let paths: BTreeSet<&String> = modes.iter().flat_map(|s| s.tokens.keys()).collect();
        for path in paths {
            let have: Vec<&str> = changed(modes, &c.modes, path);
            let file = modes
                .iter()
                .find_map(|s| s.get(path))
                .map(|t| rel(&t.file))
                .unwrap_or_default();
            if path.strip_prefix(group).is_some_and(|p| p.starts_with('.')) {
                diags.push(
                    Diagnostic::error(
                        "mode-breakpoint",
                        format!("breakpoint token `{path}` can't change by mode"),
                    )
                    .in_file(&file)
                    .in_mode(&c.name, have[0]),
                );
            }
            // Something else gives it a value in the modes that don't.
            let under = system.layers.iter().zip(0..).any(|(l, other)| match l {
                Layer::Set(s) => s.get(path).is_some(),
                Layer::Collection(_, m) => other != at && m.iter().all(|s| s.get(path).is_some()),
            });
            if have.len() < c.modes.len() && !under {
                let without: Vec<&str> = c
                    .modes
                    .iter()
                    .map(String::as_str)
                    .filter(|m| !have.contains(m))
                    .collect();
                diags.push(
                    Diagnostic::warning(
                        "mode-missing",
                        format!(
                            "token `{path}` has no value in `{}` mode {}; give it one there, or in a set",
                            c.name,
                            without.join(", ")
                        ),
                    )
                    .in_file(&file),
                );
            }
        }
        if c.by_width {
            let (known, _) = system_breakpoints(project);
            for m in c.modes.iter().filter(|m| **m != c.default) {
                if !known.iter().any(|b| b.name == *m) {
                    diags.push(
                        Diagnostic::error(
                            "unknown-breakpoint",
                            format!(
                                "`{}` has a mode `{m}`, which is not a breakpoint of the design system",
                                c.name
                            ),
                        )
                        .in_file(resolver),
                    );
                }
            }
        }
    }

    // Aliases, in the default modes and then with each other mode on its own.
    let defaults = system.defaults();
    let base = broken_aliases(&project.tokens_in(&defaults));
    let as_diag = |(file, e): &(PathBuf, TokenError)| {
        Diagnostic::error("token", e.to_string()).in_file(rel(file))
    };
    let mut in_base: BTreeMap<&String, Diagnostic> =
        base.iter().map(|(path, p)| (path, as_diag(p))).collect();
    let mut in_others = Vec::new();
    let mut every = vec![project.tokens_in(&defaults)];
    for c in &system.collections {
        let others: Vec<_> = c
            .modes
            .iter()
            .filter(|m| **m != c.default)
            .map(|m| {
                let mut modes = defaults.clone();
                modes.insert(c.name.clone(), m.clone());
                let tokens = project.tokens_in(&modes);
                let broken = broken_aliases(&tokens);
                every.push(tokens);
                (m, broken)
            })
            .collect();
        for (path, d) in &mut in_base {
            if !others.is_empty() && others.iter().all(|(_, found)| !found.contains_key(*path)) {
                d.modes.insert(c.name.clone(), c.default.clone());
            }
        }
        for (m, found) in &others {
            let new = found.iter().filter(|(path, p)| base.get(*path) != Some(p));
            in_others.extend(new.map(|(_, p)| as_diag(p).in_mode(&c.name, m)));
        }
    }
    diags.extend(in_base.into_values());
    diags.extend(in_others);
    for (file, (count, first)) in values_by_mode(every.iter().map(|t| &**t)) {
        let tokens = match count {
            1 => format!("the token {first} has"),
            n => format!("{n} tokens, such as {first}, have"),
        };
        diags.push(
            Diagnostic::warning(
                "token-value",
                format!("{tokens} a value for each mode, which can't be used; put each mode's values in a file of its own, as a collection"),
            )
            .in_file(rel(&file)),
        );
    }
    diags
}

fn changed<'a>(modes: &[TokenSet], names: &'a [String], path: &str) -> Vec<&'a str> {
    let has = modes.iter().map(|s| s.get(path).is_some());
    has.zip(names)
        .filter(|(has, _)| *has)
        .map(|(_, n)| n.as_str())
        .collect()
}

/// The tokens a value refers to: itself, or its parts when it is a composite.
pub(crate) fn aliases(v: &Json) -> Vec<&str> {
    match v {
        Json::String(s) => token_ref(s).into_iter().collect(),
        Json::Array(items) => items.iter().flat_map(aliases).collect(),
        Json::Object(o) => o.values().flat_map(aliases).collect(),
        _ => Vec::new(),
    }
}

/// Tokens with a value for each mode in one `$value`, by file: how many, and the
/// first one. One warning for a file, as such a file does it everywhere.
fn values_by_mode<'a>(
    sets: impl Iterator<Item = &'a TokenSet>,
) -> BTreeMap<PathBuf, (usize, String)> {
    let mut found: BTreeMap<&PathBuf, BTreeMap<&str, Vec<&str>>> = BTreeMap::new();
    let sets: Vec<&TokenSet> = sets.collect();
    for token in sets.iter().flat_map(|s| s.tokens.values()) {
        if let Some(modes) = token.modes_in_value() {
            found
                .entry(&token.file)
                .or_default()
                .insert(&token.path, modes);
        }
    }
    found
        .into_iter()
        .map(|(file, tokens)| {
            let (path, modes) = tokens.first_key_value().expect("only files with one");
            let first = format!("`{path}` ({})", modes.join(", "));
            (file.clone(), (tokens.len(), first))
        })
        .collect()
}

/// Tokens whose aliases lead nowhere or in a circle, by path.
fn broken_aliases(tokens: &TokenSet) -> BTreeMap<String, (PathBuf, TokenError)> {
    let mut out = BTreeMap::new();
    for (path, token) in &tokens.tokens {
        let refs = aliases(&token.value);
        // A composite's parts are aliases of their own.
        let whole = token.value.is_string();
        let problem = refs.into_iter().find_map(|r| {
            let start = if whole { path.as_str() } else { r };
            tokens.resolve(start).err()
        });
        if let Some(e) = problem {
            let e = match e {
                TokenError::Missing(p) => TokenError::Parse(format!(
                    "token `{path}` refers to `{p}`, which does not exist"
                )),
                e => e,
            };
            out.insert(path.clone(), (token.file.clone(), e));
        }
    }
    out
}
