//! Variable Routes — endpoint search that understands `{path}` variables.
//!
//! The IDE gives a search provider two seconds per call, so this plugin never builds a
//! repository-wide index. Each search finds candidate files with the host's text search
//! (the literal segments of the query), parses those files, and matches with the same
//! rules the HTTP client uses: `{var}` and `*` are one concrete segment, `**` is any
//! number of them, and request paths may carry a context path in front.

use std::collections::{BTreeMap, BTreeSet};

use openidea_plugin::search::{SearchPage, SearchProvider};
use openidea_plugin::{
    host, register_plugin, Context, Error, Event, EventKind, Invocation, Location, LogLevel, Plugin, Position,
    Project, Range, TextQuery,
};

pub mod matcher;
pub mod scan;

use scan::Route;

/// Hard safety cap; the real limit is the time budget below.
const MAX_FILES: usize = 400;
/// Matches the host returns for one literal segment before we stop asking.
const MAX_HITS: u32 = 2000;
/// The IDE allows two seconds per provider call; leave room for the host's own work.
const SCAN_BUDGET: std::time::Duration = std::time::Duration::from_millis(1500);
const METHODS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
/// Candidate file masks. The host treats one include entry as a comma-separated
/// union, so a single search asks for all three; an unmasked search is the last resort.
const INCLUDE_MASK: &str = "*Controller.java,*Api.java,*Client.java";

/// Per-project parse cache. The key is the project root, then the
/// project-relative path. A `files-changed` event drops the root's entry;
/// inheritance and constants can live in other files, so a single changed file
/// can change any controller's routes.
#[derive(Default)]
pub struct Main {
    cache: BTreeMap<String, BTreeMap<String, Vec<scan::ClassInfo>>>,
    /// Per-project resolved external constant values. A search can span many
    /// files that share the same constant, so this outlives one file read.
    constants: BTreeMap<String, BTreeMap<String, Option<String>>>,
}

impl Plugin for Main {
    fn activate(&mut self, _ctx: &Context) -> Result<(), Error> {
        host::subscribe(EventKind::FilesChanged)?;
        host::log(LogLevel::Info, "variable-routes: activated; subscribed to files-changed");
        Ok(())
    }

    fn deactivate(&mut self) {}

    fn run_command(&mut self, id: &str, _ctx: &Invocation, _arg: Option<&str>) -> Result<Option<String>, Error> {
        Err(Error::NotFound(format!("no command {id}")))
    }

    fn handle_events(&mut self, events: &[Event], _ctx: &Invocation) {
        for event in events {
            match event {
                Event::FilesChanged(changed) => match &changed.project {
                    Some(root) => {
                        self.cache.remove(root.trim_end_matches('/'));
                        self.constants.remove(root.trim_end_matches('/'));
                    }
                    None => {
                        self.cache.clear();
                        self.constants.clear();
                    }
                },
                Event::ProjectClosed(root) => {
                    self.cache.remove(root.trim_end_matches('/'));
                    self.constants.remove(root.trim_end_matches('/'));
                }
                _ => {}
            }
        }
    }
}

/// Literal segments worth searching for, longest first. Segments with a variable marker
/// cannot appear verbatim in the source, so they are not useful as needles.
fn needles(query: &str) -> Vec<String> {
    let parts: Vec<&str> = if !query.contains('/') && looks_like_handler(query) {
        query.split('.').collect()
    } else {
        query.split('/').collect()
    };
    let mut out: Vec<String> = parts
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| s.len() >= 3 && !s.contains(['{', '}', '*', ' ']))
        .collect();
    out.sort_by_key(|s| std::cmp::Reverse(s.len()));
    out.truncate(2);
    out
}

/// A query of the form `Class.method` names a handler, not a URL path. Dots
/// inside a path are left alone; only a path-free identifier chain splits.
fn looks_like_handler(query: &str) -> bool {
    let parts: Vec<&str> = query.split('.').collect();
    parts.len() >= 2
        && parts.iter().all(|part| {
            let mut chars = part.chars();
            chars.next().is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$')
                && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        })
}

/// Split a leading HTTP method off the query ("GET /a/b").
fn split_query(raw: &str) -> (&str, &str) {
    let t = raw.trim();
    if let Some(at) = t.find(' ') {
        let head = &t[..at];
        if METHODS.iter().any(|m| m.eq_ignore_ascii_case(head)) {
            return (head, t[at + 1..].trim());
        }
    }
    ("", t)
}

fn score(query: &str, route: &Route) -> Option<i64> {
    let url = route.path.as_str();
    if url == query {
        return Some(1000);
    }
    if url.ends_with(query) {
        return Some(900);
    }
    if matcher::reaches(query, url) {
        return Some(850);
    }
    if url.contains(query) {
        return Some(700);
    }
    if route.handler == query || route.handler.ends_with(query) {
        return Some(600);
    }
    if route.handler.contains(query) {
        return Some(500);
    }
    None
}

fn item(route: &Route, rel: &str) -> openidea_plugin::search::SearchItem {
    let method = if route.methods.is_empty() {
        "*".to_owned()
    } else {
        route.methods.join(",")
    };
    let description = match &route.source {
        Some(source) => format!("{} · {rel}:{} · via {source}", route.handler, route.line + 1),
        None => format!("{} · {rel}:{}", route.handler, route.line + 1),
    };
    openidea_plugin::search::SearchItem {
        id: format!("route:{rel}:{}:{}", route.line, route.path),
        title: format!("{method} {}", route.path),
        description: Some(description),
        target: openidea_plugin::search::SearchTarget::Location(Location {
            path: rel.to_owned(),
            range: Range {
                start: Position::new(route.line, route.col),
                end: Position::new(route.line, route.col + 1),
            },
        }),
    }
}

/// Append candidate paths, deduplicating and stopping at the file cap. Reaching
/// the cap means more candidates may exist, so the search is truncated.
fn add_candidates<F: Fn(&str) -> String>(
    files: &mut BTreeSet<String>,
    matches: Vec<openidea_plugin::TextMatch>,
    rel_of: &F,
    truncated: &mut bool,
) {
    for m in matches {
        if files.len() >= MAX_FILES {
            *truncated = true;
            break;
        }
        files.insert(rel_of(&m.location.path));
    }
    if files.len() >= MAX_FILES {
        *truncated = true;
    }
}

/// The value of a constant declared by exactly one project file. A name found
/// in two files is ambiguous and stays unresolved; so does a name whose search
/// hits the result cap, because uniqueness can no longer be established.
fn project_constant(
    project: &Project,
    rel_of: &impl Fn(&str) -> String,
    cache: &mut BTreeMap<String, Option<String>>,
    name: &str,
    deadline: std::time::Instant,
) -> Option<String> {
    if let Some(cached) = cache.get(name) {
        return cached.clone();
    }
    if std::time::Instant::now() >= deadline {
        // Do not cache a miss caused by running out of time: a later search
        // must still be able to resolve the constant.
        return None;
    }
    let query = TextQuery {
        pattern: format!("{name} ="),
        regex: false,
        case_sensitive: true,
        whole_word: false,
        include: Vec::new(),
        exclude: Vec::new(),
    };
    let Ok(found) = project.search_text(&query, MAX_HITS) else {
        return None;
    };
    if found.limit_hit {
        cache.insert(name.to_owned(), None);
        return None;
    }
    let mut files: BTreeSet<String> = BTreeSet::new();
    let mut found_value = None;
    let mut declarations = 0usize;
    for hit in found.matches {
        if std::time::Instant::now() >= deadline {
            return None;
        }
        let rel = rel_of(&hit.location.path);
        if !files.insert(rel.clone()) {
            continue;
        }
        let Ok(text) = project.read_file(&rel) else { continue };
        if let Some(value) = scan::constant_decl(&text, name) {
            declarations += 1;
            if declarations > 1 {
                break;
            }
            found_value = value;
        }
    }
    let value = if declarations == 1 { found_value } else { None };
    cache.insert(name.to_owned(), value.clone());
    value
}

/// Cross-file lookups for one search: candidate types, loaded parent types,
/// external constants, and the shared time budget.
struct Resolver<'a, F: Fn(&str) -> String> {
    project: &'a Project,
    rel_of: &'a F,
    constants: &'a mut BTreeMap<String, Option<String>>,
    deadline: std::time::Instant,
    /// Type name to its declaration; `None` caches a completed lookup miss.
    types: BTreeMap<String, Option<scan::ClassInfo>>,
}

impl<'a, F: Fn(&str) -> String> Resolver<'a, F> {
    fn new(
        project: &'a Project,
        rel_of: &'a F,
        scanned_files: &[(String, Vec<scan::ClassInfo>)],
        constants: &'a mut BTreeMap<String, Option<String>>,
        deadline: std::time::Instant,
    ) -> Self {
        let mut types = BTreeMap::new();
        for (_, infos) in scanned_files {
            for info in infos {
                types.entry(info.name.clone()).or_insert_with(|| Some(info.clone()));
            }
        }
        Self { project, rel_of, constants, deadline, types }
    }

    fn expired(&self) -> bool {
        std::time::Instant::now() >= self.deadline
    }

    /// Look up a class or interface by name in another file. The searches are
    /// the literals `class <Name>` and `interface <Name>`, so usage sites are
    /// not mistaken for declarations.
    fn find_type(&mut self, name: &str) -> Option<scan::ClassInfo> {
        for keyword in ["class", "interface"] {
            if self.expired() {
                return None;
            }
            let query = TextQuery {
                pattern: format!("{keyword} {name}"),
                regex: false,
                case_sensitive: false,
                whole_word: false,
                include: Vec::new(),
                exclude: Vec::new(),
            };
            let Ok(found) = self.project.search_text(&query, MAX_HITS) else {
                continue;
            };
            for hit in found.matches {
                if self.expired() {
                    return None;
                }
                let rel = (self.rel_of)(&hit.location.path);
                let Ok(text) = self.project.read_file(&rel) else { continue };
                let info = {
                    let mut resolve = |key: &str| {
                        project_constant(self.project, self.rel_of, self.constants, key, self.deadline)
                    };
                    scan::class_info_with(&text, name, &mut resolve)
                };
                if let Some(info) = info {
                    return Some(info);
                }
            }
        }
        None
    }

    fn load_type(&mut self, name: &str) -> Option<scan::ClassInfo> {
        if let Some(cached) = self.types.get(name) {
            return cached.clone();
        }
        let found = self.find_type(name);
        if !self.expired() {
            self.types.insert(name.to_owned(), found.clone());
        }
        found
    }

    /// The first class-level mapping declared by a type's parents, at most two
    /// levels up. Lookups check the candidate files first, then the project.
    fn class_prefix(&mut self, info: &scan::ClassInfo) -> Vec<String> {
        if let Some(mapping) = &info.mappings {
            return mapping.clone();
        }
        let mut level = info.parents.clone();
        for _ in 0..2 {
            if level.is_empty() {
                break;
            }
            let mut next = Vec::new();
            for name in level {
                if self.expired() {
                    return vec![String::new()];
                }
                if let Some(parent) = self.load_type(&name) {
                    if let Some(mapping) = parent.mappings {
                        return mapping;
                    }
                    for grandparent in parent.parents {
                        if !next.contains(&grandparent) {
                            next.push(grandparent);
                        }
                    }
                }
            }
            level = next;
        }
        vec![String::new()]
    }

    /// The first interface method (name and parameter types) that supplies a
    /// mapping, visited in `implements`/`extends` source order.
    fn interface_method(
        &mut self,
        parents: &[String],
        method: &scan::MethodInfo,
    ) -> Option<(String, scan::MethodMapping)> {
        let mut visited = BTreeSet::new();
        self.visit_interface_method(parents, method, &mut visited)
    }

    fn visit_interface_method(
        &mut self,
        parents: &[String],
        method: &scan::MethodInfo,
        visited: &mut BTreeSet<String>,
    ) -> Option<(String, scan::MethodMapping)> {
        for name in parents {
            if self.expired() {
                return None;
            }
            if !visited.insert(name.clone()) {
                continue;
            }
            let Some(info) = self.load_type(name) else { continue };
            if info.kind == scan::TypeKind::Interface
                && let Some(found) = info.methods.iter().find(|candidate| {
                    candidate.name == method.name && candidate.parameters == method.parameters
                })
                && let Some(mapping) = &found.mapping
            {
                return Some((name.clone(), mapping.clone()));
            }
            if let Some(found) = self.visit_interface_method(&info.parents, method, visited) {
                return Some(found);
            }
        }
        None
    }
}

/// Expand every candidate file into the routes it contributes, applying
/// class-level inheritance and method-level interface mappings.
fn routes_for_method(
    handler: &str,
    prefixes: &[String],
    method: &scan::MethodInfo,
    mapping: &scan::MethodMapping,
    inherited: bool,
    source: Option<String>,
    seen_paths: &mut BTreeSet<(String, String)>,
) -> Vec<Route> {
    let mut routes = Vec::new();
    for prefix in prefixes {
        for path in &mapping.paths {
            let route_path = scan::join_paths(prefix, path);
            let key = (route_path.clone(), mapping.methods.join(","));
            if !seen_paths.insert(key) {
                continue;
            }
            routes.push(Route {
                methods: mapping.methods.clone(),
                path: route_path,
                handler: format!("{handler}.{}", method.name),
                line: if inherited { method.line } else { mapping.line },
                col: if inherited { method.col } else { mapping.col },
                source: source.clone(),
            });
        }
    }
    routes
}

/// Expand every candidate file into the routes it contributes. Class rows are
/// resolved first so a route actually produced from an interface is known
/// before that interface's own row is considered for suppression.
fn resolve_routes(
    project: &Project,
    rel_of: &impl Fn(&str) -> String,
    scanned_files: &[(String, Vec<scan::ClassInfo>)],
    constants: &mut BTreeMap<String, Option<String>>,
    deadline: std::time::Instant,
) -> Vec<(String, Route)> {
    let has_interface_candidate = scanned_files
        .iter()
        .any(|(_, infos)| infos.iter().any(|info| info.kind == scan::TypeKind::Interface));
    let mut used_interfaces: BTreeSet<String> = BTreeSet::new();
    let mut resolved: Vec<(String, String, scan::TypeKind, Vec<Route>)> = Vec::new();
    let mut resolver = Resolver::new(project, rel_of, scanned_files, constants, deadline);

    for (rel, infos) in scanned_files {
        for info in infos {
            let mut routes = Vec::new();
            let mut seen_paths: BTreeSet<(String, String)> = BTreeSet::new();
            if info.kind == scan::TypeKind::Interface {
                let prefixes = info.mappings.clone().unwrap_or_else(|| vec![String::new()]);
                for method in &info.methods {
                    let Some(mapping) = &method.mapping else { continue };
                    routes.extend(routes_for_method(
                        &info.name,
                        &prefixes,
                        method,
                        mapping,
                        false,
                        None,
                        &mut seen_paths,
                    ));
                }
            } else {
                let prefixes = resolver.class_prefix(info);
                for method in &info.methods {
                    if let Some(mapping) = &method.mapping {
                        if has_interface_candidate
                            && let Some((source, _)) = resolver.interface_method(&info.parents, method)
                        {
                            used_interfaces.insert(source);
                        }
                        routes.extend(routes_for_method(
                            &info.name,
                            &prefixes,
                            method,
                            mapping,
                            false,
                            None,
                            &mut seen_paths,
                        ));
                        continue;
                    }
                    if let Some((source, mapping)) = resolver.interface_method(&info.parents, method) {
                        used_interfaces.insert(source.clone());
                        routes.extend(routes_for_method(
                            &info.name,
                            &prefixes,
                            method,
                            &mapping,
                            true,
                            Some(source),
                            &mut seen_paths,
                        ));
                    }
                }
            }
            resolved.push((rel.clone(), info.name.clone(), info.kind, routes));
        }
    }

    let mut out = Vec::new();
    for (rel, name, kind, routes) in resolved {
        if kind == scan::TypeKind::Interface && used_interfaces.contains(&name) {
            continue;
        }
        for route in routes {
            out.push((rel.clone(), route));
        }
    }
    out
}

impl SearchProvider for Main {
    fn search(&mut self, category: &str, raw: &str, limit: u32, ctx: &Invocation) -> Result<SearchPage, Error> {
        if !matches!(category, "routes" | "endpoints" | "paths") {
            return Ok(SearchPage { items: Vec::new(), has_more: false });
        }
        let (method, query) = split_query(raw);
        let method = if method.is_empty() { None } else { Some(method.to_ascii_uppercase()) };
        if query.is_empty() {
            return Ok(SearchPage { items: Vec::new(), has_more: false });
        }
        let needles = needles(query);
        if needles.is_empty() {
            return Ok(SearchPage { items: Vec::new(), has_more: false });
        }
        let Some(project) = ctx.project() else {
            return Ok(SearchPage { items: Vec::new(), has_more: false });
        };
        let root = project.root().unwrap_or_default();
        let cache_root = root.trim_end_matches('/');
        let rel_of = |path: &str| -> String {
            path.strip_prefix(&root)
                .map(|rest| rest.trim_start_matches('/').to_owned())
                .filter(|rest| !rest.is_empty())
                .unwrap_or_else(|| path.to_owned())
        };

        let started = std::time::Instant::now();
        let mut files: BTreeSet<String> = BTreeSet::new();
        let mut candidates_truncated = false;
        for needle in &needles {
            let query = TextQuery {
                pattern: needle.clone(),
                regex: false,
                case_sensitive: false,
                whole_word: false,
                include: vec![INCLUDE_MASK.to_owned()],
                exclude: Vec::new(),
            };
            let hit = match project.search_text(&query, MAX_HITS) {
                Ok(found) => {
                    candidates_truncated |= found.limit_hit;
                    let hit = !found.matches.is_empty();
                    add_candidates(&mut files, found.matches, &rel_of, &mut candidates_truncated);
                    hit
                }
                Err(_) => false,
            };
            if !hit && files.len() < MAX_FILES {
                let query = TextQuery {
                    pattern: needle.clone(),
                    regex: false,
                    case_sensitive: false,
                    whole_word: false,
                    include: Vec::new(),
                    exclude: Vec::new(),
                };
                if let Ok(found) = project.search_text(&query, MAX_HITS) {
                    candidates_truncated |= found.limit_hit;
                    add_candidates(&mut files, found.matches, &rel_of, &mut candidates_truncated);
                }
            }
            if files.len() >= MAX_FILES {
                break;
            }
        }

        let deadline = std::time::Instant::now() + SCAN_BUDGET;
        let constants = self.constants.entry(cache_root.to_owned()).or_default();
        let mut truncated = candidates_truncated;
        let mut read_ok = 0usize;
        let mut cached_hits = 0usize;
        let mut routes_seen = 0usize;
        let mut best: Vec<(i64, openidea_plugin::search::SearchItem)> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut scanned_files: Vec<(String, Vec<scan::ClassInfo>)> = Vec::new();
        for rel in &files {
            let cached = self.cache.get(cache_root).and_then(|files| files.get(rel)).cloned();
            let types = if let Some(cached) = cached {
                cached_hits += 1;
                cached
            } else {
                if std::time::Instant::now() >= deadline {
                    truncated = true;
                    break;
                }
                let Ok(text) = project.read_file(rel) else { continue };
                read_ok += 1;
                let types = {
                    let mut resolve =
                        |name: &str| project_constant(&project, &rel_of, constants, name, deadline);
                    scan::types_with(&text, &mut resolve)
                };
                if std::time::Instant::now() < deadline {
                    self.cache.entry(cache_root.to_owned()).or_default().insert(rel.clone(), types.clone());
                }
                types
            };
            scanned_files.push((rel.clone(), types));
        }
        for (rel, route) in resolve_routes(&project, &rel_of, &scanned_files, constants, deadline) {
            routes_seen += 1;
            if let Some(filter) = method.as_deref()
                && !route.methods.is_empty()
                && !route.methods.iter().any(|m| m == filter)
            {
                continue;
            }
            let Some(rank) = score(query, &route) else { continue };
            let key = format!("{rel}:{}:{}", route.line, route.path);
            if !seen.insert(key) {
                continue;
            }
            best.push((rank, item(&route, &rel)));
        }
        host::log(
            LogLevel::Info,
            &format!(
                "variable-routes: query={query:?} files={} cached={cached_hits} read_ok={read_ok} routes={routes_seen} matched={} ms={} truncated={} sample={:?}",
                files.len(),
                best.len(),
                started.elapsed().as_millis(),
                truncated,
                files.iter().take(2).collect::<Vec<_>>()
            ),
        );
        best.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.title.len().cmp(&b.1.title.len())));
        let has_more = truncated || best.len() > limit as usize;
        let items: Vec<_> = best.into_iter().take(limit as usize).map(|(_, item)| item).collect();
        Ok(SearchPage { items, has_more })
    }
}

register_plugin!(Main, search);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needles_skip_error_placeholders_and_short_words() {
        let expected: Vec<String> = ["orders", "items"].into_iter().map(str::to_owned).collect();
        assert_eq!(needles("orders/42/{orderId}/items"), expected);
        assert!(needles("/a/{id}").is_empty());
    }

    #[test]
    fn a_dotted_handler_query_splits_into_its_parts() {
        assert_eq!(
            needles("OrderController.listOrders"),
            vec!["OrderController".to_string(), "listOrders".to_string()]
        );
        assert_eq!(needles("v1.0"), vec!["v1.0".to_string()]);
        assert_eq!(
            needles("orders/detail.product"),
            vec!["detail.product".to_string(), "orders".to_string()]
        );
    }

    #[test]
    fn a_method_prefix_is_split_off() {
        assert_eq!(split_query("GET /a/b"), ("GET", "/a/b"));
        assert_eq!(split_query("/a/b"), ("", "/a/b"));
        assert_eq!(split_query("tmp/there"), ("", "tmp/there"));
    }

    #[test]
    fn finds_a_concrete_value_where_the_source_has_a_variable() {
        use openidea_plugin::{TextMatch, TextSearch};

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            "@RestController\n@RequestMapping(ExternalPaths.CTX + \"/api/orders/{orderId}\")\npublic class OrderController {\n    @PostMapping(\"/items\")\n    public Object list() { return null; }\n}",
        );
        host.on_search(|q, _| {
            let matches = if q.pattern.contains("items") || q.pattern.contains("orders") {
                vec![TextMatch {
                    location: Location {
                        path: "src/OrderController.java".into(),
                        range: Range {
                            start: Position::new(4, 0),
                            end: Position::new(4, 1),
                        },
                    },
                    line: "    @PostMapping(\"/items\")".into(),
                }]
            } else {
                Vec::new()
            };
            Ok(TextSearch { matches, limit_hit: false })
        });

        let mut plugin = Main::default();
        let page = plugin
            .search("routes", "orders/42/items", 20, &host.invocation())
            .unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "POST /api/orders/{orderId}/items");
    }

    #[test]
    fn a_shared_external_constant_is_resolved_once_per_search() {
        use openidea_plugin::{TextMatch, TextSearch};
        use std::sync::{Arc, Mutex};

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file("src/Consts.java", "class Consts {\n    static final String PREFIX = \"/api\";\n}");
        host.add_file(
            "src/AController.java",
            "@RestController\n@RequestMapping(Consts.PREFIX + \"/a\")\nclass AController {\n    @GetMapping(\"/x\")\n    Object x() { return null; }\n}",
        );
        host.add_file(
            "src/BController.java",
            "@RestController\n@RequestMapping(Consts.PREFIX + \"/b\")\nclass BController {\n    @GetMapping(\"/y\")\n    Object y() { return null; }\n}",
        );
        let patterns = Arc::new(Mutex::new(Vec::new()));
        let seen = patterns.clone();
        host.on_search(move |q, _| {
            seen.lock().unwrap().push(q.pattern.clone());
            let hit = |path: &str| TextMatch {
                location: Location {
                    path: path.into(),
                    range: Range {
                        start: Position::new(0, 0),
                        end: Position::new(0, 1),
                    },
                },
                line: String::new(),
            };
            let matches = if q.pattern == "api" {
                vec![hit("src/AController.java"), hit("src/BController.java")]
            } else if q.pattern.contains("PREFIX") {
                vec![hit("src/Consts.java")]
            } else {
                Vec::new()
            };
            Ok(TextSearch { matches, limit_hit: false })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "api", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 2, "{:?}", page.items);

        let patterns = patterns.lock().unwrap();
        let constant_searches = patterns.iter().filter(|p| p.contains("PREFIX")).count();
        assert_eq!(constant_searches, 1, "{patterns:?}");
    }

    fn search_hit(path: &str) -> openidea_plugin::TextSearch {
        use openidea_plugin::{TextMatch, TextSearch};

        TextSearch {
            matches: vec![TextMatch {
                location: Location {
                    path: path.into(),
                    range: Range {
                        start: Position::new(0, 0),
                        end: Position::new(0, 1),
                    },
                },
                line: String::new(),
            }],
            limit_hit: false,
        }
    }

    fn search_hits(paths: &[&str]) -> openidea_plugin::TextSearch {
        use openidea_plugin::{TextMatch, TextSearch};

        TextSearch {
            matches: paths
                .iter()
                .map(|path| TextMatch {
                    location: Location {
                        path: (*path).into(),
                        range: Range {
                            start: Position::new(0, 0),
                            end: Position::new(0, 1),
                        },
                    },
                    line: String::new(),
                })
                .collect(),
            limit_hit: false,
        }
    }

    #[test]
    fn a_bare_request_mapping_answers_every_method_filter() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/PingController.java",
            "@RestController\nclass PingController {\n    @RequestMapping(\"/ping\")\n    public String ping() { return \"pong\"; }\n}",
        );
        host.on_search(|q, _| {
            Ok(if q.pattern == "ping" {
                search_hit("src/PingController.java")
            } else {
                TextSearch::default()
            })
        });

        let mut plugin = Main::default();
        for query in ["GET /ping", "POST /ping", "DELETE /ping", "get /ping"] {
            let page = plugin.search("routes", query, 20, &host.invocation()).unwrap();
            assert_eq!(page.items.len(), 1, "{query}: {:?}", page.items);
            assert_eq!(page.items[0].title, "* /ping");
        }
    }

    #[test]
    fn a_method_array_answers_each_listed_filter_only() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/MultiController.java",
            "@RestController\nclass MultiController {\n    @RequestMapping(value = \"/multi\", method = {RequestMethod.GET, RequestMethod.POST})\n    public void multi() {}\n}",
        );
        host.on_search(|q, _| {
            Ok(if q.pattern == "multi" {
                search_hit("src/MultiController.java")
            } else {
                TextSearch::default()
            })
        });

        let mut plugin = Main::default();
        for query in ["GET /multi", "POST /multi"] {
            let page = plugin.search("routes", query, 20, &host.invocation()).unwrap();
            assert_eq!(page.items.len(), 1, "{query}: {:?}", page.items);
            assert_eq!(page.items[0].title, "GET,POST /multi");
        }
        let page = plugin.search("routes", "DELETE /multi", 20, &host.invocation()).unwrap();
        assert!(page.items.is_empty(), "{:?}", page.items);
    }

    #[test]
    fn an_api_named_controller_is_found_through_its_mask() {
        use openidea_plugin::TextSearch;
        use std::cell::RefCell;
        use std::rc::Rc;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/AuditTransferApi.java",
            "@RestController\n@RequestMapping(PREFIX_AUDIT + \"/audit/transfers\")\nclass AuditTransferApi {\n    @PostMapping(\"/callback\")\n    public void callback() {}\n}",
        );
        let masks = Rc::new(RefCell::new(Vec::new()));
        let seen = masks.clone();
        host.on_search(move |q, _| {
            seen.borrow_mut().push(q.include.clone());
            let hit = q.include.iter().any(|masks| masks.contains("*Api.java"));
            Ok(if hit {
                search_hit("src/AuditTransferApi.java")
            } else {
                TextSearch::default()
            })
        });

        let mut plugin = Main::default();
        let page = plugin
            .search("routes", "audit/transfers/callback", 20, &host.invocation())
            .unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "POST /audit/transfers/callback");
        assert!(
            masks.borrow().iter().any(|include| include.iter().any(|masks| masks.contains("*Api.java"))),
            "{:?}",
            masks.borrow()
        );
    }

    #[test]
    fn a_full_path_with_a_variable_is_found() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderDetailsController.java",
            "@RestController\n@RequestMapping(\"/api/orders/{orderId}\" + ExternalPaths.CONTEXT_PATH + \"/details\")\nclass OrderDetailsController {\n    @GetMapping(\"/get\")\n    public void get() {}\n}",
        );
        host.on_search(|q, _| {
            let hit = q.pattern == "details" || q.pattern == "orders";
            Ok(if hit {
                search_hit("src/OrderDetailsController.java")
            } else {
                TextSearch::default()
            })
        });

        let mut plugin = Main::default();
        for query in [
            "/api/orders/{orderId}/details/get",
            "/api/orders/42/details/get",
            "orders/customer/details/get",
        ] {
            let page = plugin.search("routes", query, 20, &host.invocation()).unwrap();
            assert_eq!(page.items.len(), 1, "{query}: {:?}", page.items);
            assert_eq!(page.items[0].title, "GET /api/orders/{orderId}/details/get");
        }
    }

    #[test]
    fn a_client_named_controller_is_found_through_its_mask() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/RemoteClient.java",
            "@RestController\n@RequestMapping(\"/remote\")\nclass RemoteClient {\n    @PostMapping(\"/client/ping\")\n    public void ping() {}\n}",
        );
        host.on_search(|q, _| {
            let hit = q.include.iter().any(|masks| masks.contains("*Client.java"));
            Ok(if hit {
                search_hit("src/RemoteClient.java")
            } else {
                TextSearch::default()
            })
        });

        let mut plugin = Main::default();
        let page = plugin
            .search("routes", "remote/client/ping", 20, &host.invocation())
            .unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "POST /remote/client/ping");
    }

    #[test]
    fn a_same_file_interface_supplies_the_class_mapping() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            "@RequestMapping(\"/api/orders\")\ninterface OrderApi {\n}\n\n@RestController\nclass OrderController implements OrderApi {\n    @GetMapping(\"/{id}\")\n    public Object one() { return null; }\n}",
        );
        host.on_search(|q, _| {
            Ok(if q.pattern == "orders" {
                search_hit("src/OrderController.java")
            } else {
                TextSearch::default()
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "orders/42", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /api/orders/{id}");
    }

    #[test]
    fn an_interface_in_another_file_supplies_the_class_mapping() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            "@RestController\nclass OrderController implements OrderApi {\n    @GetMapping(\"/orders/{id}\")\n    public Object one() { return null; }\n}",
        );
        host.add_file(
            "src/OrderApi.java",
            "@RequestMapping(\"/api\")\ninterface OrderApi {\n}",
        );
        host.on_search(|q, _| {
            let hit = if q.pattern.starts_with("interface ") {
                Some("src/OrderApi.java")
            } else if q.pattern == "orders" {
                Some("src/OrderController.java")
            } else {
                None
            };
            Ok(match hit {
                Some(path) => search_hit(path),
                None => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin
            .search("routes", "/api/orders/42", 20, &host.invocation())
            .unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /api/orders/{id}");
    }

    #[test]
    fn a_controllers_own_mapping_wins_over_its_interface() {
        use openidea_plugin::TextSearch;
        use std::cell::RefCell;
        use std::rc::Rc;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OwnController.java",
            "@RestController\n@RequestMapping(\"/api/own\")\nclass OwnController implements OrderApi {\n    @GetMapping(\"/orders\")\n    public void orders() {}\n}",
        );
        let patterns = Rc::new(RefCell::new(Vec::new()));
        let seen = patterns.clone();
        host.on_search(move |q, _| {
            seen.borrow_mut().push(q.pattern.clone());
            Ok(if q.pattern == "orders" {
                search_hit("src/OwnController.java")
            } else {
                TextSearch::default()
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "orders", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /api/own/orders");
        assert!(
            !patterns.borrow().iter().any(|pattern| pattern.starts_with("interface ")),
            "{:?}",
            patterns.borrow()
        );
    }

    #[test]
    fn an_interface_two_levels_up_supplies_the_class_mapping() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/DepthController.java",
            "@RestController\nclass DepthController implements FirstApi {\n    @GetMapping(\"/thing\")\n    public void thing() {}\n}",
        );
        host.add_file("src/FirstApi.java", "interface FirstApi extends SecondApi {\n}");
        host.add_file("src/SecondApi.java", "@RequestMapping(\"/deep\")\ninterface SecondApi {\n}");
        host.on_search(|q, _| {
            let hit = if q.pattern == "interface FirstApi" {
                Some("src/FirstApi.java")
            } else if q.pattern == "interface SecondApi" {
                Some("src/SecondApi.java")
            } else if q.pattern == "thing" {
                Some("src/DepthController.java")
            } else {
                None
            };
            Ok(match hit {
                Some(path) => search_hit(path),
                None => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "thing", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /deep/thing");
    }

    #[test]
    fn inheritance_stops_after_two_levels() {
        use openidea_plugin::TextSearch;
        use std::cell::RefCell;
        use std::rc::Rc;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/DeepController.java",
            "@RestController\nclass DeepController implements FirstApi {\n    @GetMapping(\"/thing\")\n    public void thing() {}\n}",
        );
        host.add_file("src/FirstApi.java", "interface FirstApi extends SecondApi {\n}");
        host.add_file("src/SecondApi.java", "interface SecondApi extends ThirdApi {\n}");
        host.add_file("src/ThirdApi.java", "@RequestMapping(\"/too-deep\")\ninterface ThirdApi {\n}");
        let patterns = Rc::new(RefCell::new(Vec::new()));
        let seen = patterns.clone();
        host.on_search(move |q, _| {
            seen.borrow_mut().push(q.pattern.clone());
            let hit = if q.pattern == "interface FirstApi" {
                Some("src/FirstApi.java")
            } else if q.pattern == "interface SecondApi" {
                Some("src/SecondApi.java")
            } else if q.pattern == "interface ThirdApi" {
                Some("src/ThirdApi.java")
            } else if q.pattern == "thing" {
                Some("src/DeepController.java")
            } else {
                None
            };
            Ok(match hit {
                Some(path) => search_hit(path),
                None => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "thing", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /thing");
        assert!(
            !patterns.borrow().iter().any(|pattern| pattern == "interface ThirdApi"),
            "{:?}",
            patterns.borrow()
        );
    }

    #[test]
    fn an_unresolvable_interface_leaves_the_route_alone() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/LostController.java",
            "@RestController\nclass LostController implements MissingApi {\n    @GetMapping(\"/thing\")\n    public void thing() {}\n}",
        );
        host.on_search(|q, _| {
            Ok(if q.pattern == "thing" {
                search_hit("src/LostController.java")
            } else {
                TextSearch::default()
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "thing", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /thing");
    }
    #[test]
    fn a_same_file_interface_method_mapping_combines_with_the_class_prefix() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            "interface OrderApi {\n    @GetMapping(\"/orders/{id}\")\n    Object get(Long id);\n}\n\n@RestController\n@RequestMapping(\"/admin\")\nclass OrderController implements OrderApi {\n    @Override\n    public Object get(Long id) { return null; }\n}",
        );
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "admin" | "orders" => search_hit("src/OrderController.java"),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "admin/orders/42", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /admin/orders/{id}");
        assert!(
            page.items[0].description.as_deref().unwrap_or("").contains("OrderController.get"),
            "{:?}",
            page.items[0]
        );
    }

    #[test]
    fn an_interface_method_mapping_in_another_file_is_found() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            "@RestController\n@RequestMapping(\"/admin\")\nclass OrderController implements OrderApi {\n    @Override\n    public Object get(Long id) { return null; }\n}",
        );
        host.add_file(
            "src/OrderApi.java",
            "interface OrderApi {\n    @GetMapping(\"/orders/{id}\")\n    Object get(Long id);\n}",
        );
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "admin" | "orders" => search_hits(&["src/OrderController.java", "src/OrderApi.java"]),
                "interface OrderApi" => search_hit("src/OrderApi.java"),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "admin/orders/42", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /admin/orders/{id}");
        assert!(
            page.items[0].description.as_deref().unwrap_or("").contains("OrderController.get"),
            "{:?}",
            page.items[0]
        );
    }

    #[test]
    fn an_interface_mapping_is_found_when_the_interface_file_is_not_a_candidate() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            r#"@RestController
@RequestMapping("/admin")
class OrderController implements OrderApi {
    @Override
    public Object get(Long id) { return null; }
}"#,
        );
        host.add_file(
            "src/OrderApi.java",
            r#"interface OrderApi {
    @GetMapping("/orders/{id}")
    Object get(Long id);
}"#,
        );
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "admin" => search_hit("src/OrderController.java"),
                "interface OrderApi" => search_hit("src/OrderApi.java"),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "admin", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /admin/orders/{id}");
        assert!(
            page.items[0].description.as_deref().unwrap_or("").contains("via OrderApi"),
            "{:?}",
            page.items[0]
        );
    }

    #[test]
    fn an_interface_class_mapping_is_combined_with_its_method_mapping() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            r#"@RestController
class OrderController implements OrderApi {
    @Override
    public Object get(Long id) { return null; }
}"#,
        );
        host.add_file(
            "src/OrderApi.java",
            r#"@RequestMapping("/api")
interface OrderApi {
    @GetMapping("/orders")
    Object get(Long id);
}"#,
        );
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "api" | "orders" => search_hits(&["src/OrderController.java", "src/OrderApi.java"]),
                "interface OrderApi" => search_hit("src/OrderApi.java"),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "api/orders", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /api/orders");
        assert!(
            page.items[0].description.as_deref().unwrap_or("").contains("via OrderApi"),
            "{:?}",
            page.items[0]
        );
    }

    #[test]
    fn a_controllers_own_method_mapping_wins_over_the_interface_method() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            "@RestController\n@RequestMapping(\"/admin\")\nclass OrderController implements OrderApi {\n    @GetMapping(\"/custom\")\n    public Object get(Long id) { return null; }\n}",
        );
        host.add_file(
            "src/OrderApi.java",
            "interface OrderApi {\n    @GetMapping(\"/orders/{id}\")\n    Object get(Long id);\n}",
        );
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "admin" => search_hits(&["src/OrderController.java", "src/OrderApi.java"]),
                "interface OrderApi" => search_hit("src/OrderApi.java"),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "admin", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /admin/custom");
    }

    #[test]
    fn a_controller_without_a_class_mapping_keeps_the_interface_method_path() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            "@RestController\nclass OrderController implements OrderApi {\n    @Override\n    public Object get(Long id) { return null; }\n}",
        );
        host.add_file(
            "src/OrderApi.java",
            "interface OrderApi {\n    @GetMapping(\"/orders/{id}\")\n    Object get(Long id);\n}",
        );
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "orders" => search_hits(&["src/OrderController.java", "src/OrderApi.java"]),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "orders/42", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /orders/{id}");
        assert!(
            page.items[0].description.as_deref().unwrap_or("").contains("OrderController.get"),
            "{:?}",
            page.items[0]
        );
    }

    #[test]
    fn an_interface_without_an_implementing_controller_keeps_its_row() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderApi.java",
            "interface OrderApi {\n    @GetMapping(\"/orders/{id}\")\n    Object get(Long id);\n}",
        );
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "orders" => search_hit("src/OrderApi.java"),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "orders/42", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /orders/{id}");
        assert!(
            page.items[0].description.as_deref().unwrap_or("").contains("OrderApi.get"),
            "{:?}",
            page.items[0]
        );
    }

    #[test]
    fn overloaded_methods_match_the_interface_by_parameter_types() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            r#"@RestController
@RequestMapping("/admin")
class OrderController implements OrderApi {
    public Object get(Long id) { return null; }
    public Object get(String code) { return null; }
}"#,
        );
        host.add_file(
            "src/OrderApi.java",
            r#"interface OrderApi {
    @GetMapping("/orders/{id}")
    Object get(Long id);
    @GetMapping("/orders/code/{code}")
    Object get(String code);
}"#,
        );
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "admin" => search_hit("src/OrderController.java"),
                "interface OrderApi" => search_hit("src/OrderApi.java"),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "admin/orders", 20, &host.invocation()).unwrap();
        let titles: Vec<&str> = page.items.iter().map(|item| item.title.as_str()).collect();
        assert_eq!(titles, ["GET /admin/orders/{id}", "GET /admin/orders/code/{code}"], "{:?}", page.items);
    }

    #[test]
    fn an_interface_extends_a_parent_interface_method() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            r#"@RestController
@RequestMapping("/admin")
class OrderController implements OrderApi {
    public Object get(Long id) { return null; }
}"#,
        );
        host.add_file(
            "src/OrderApi.java",
            r#"interface OrderApi extends BaseApi {
}"#,
        );
        host.add_file(
            "src/BaseApi.java",
            r#"interface BaseApi {
    @GetMapping("/orders/{id}")
    Object get(Long id);
}"#,
        );
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "admin" | "orders" => search_hit("src/OrderController.java"),
                "interface OrderApi" => search_hit("src/OrderApi.java"),
                "interface BaseApi" => search_hit("src/BaseApi.java"),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "admin/orders/42", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /admin/orders/{id}");
        assert!(
            page.items[0].description.as_deref().unwrap_or("").contains("via BaseApi"),
            "{:?}",
            page.items[0]
        );
    }

    #[test]
    fn interface_methods_are_visited_in_implements_source_order() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            "interface AlphaApi {\n    @GetMapping(\"/alpha\")\n    Object get(Long id);\n}\ninterface BetaApi {\n    @GetMapping(\"/beta\")\n    Object get(Long id);\n}\n@RestController\nclass OrderController implements BetaApi, AlphaApi {\n    @Override\n    public Object get(Long id) { return null; }\n}",
        );
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "alpha" | "beta" => search_hit("src/OrderController.java"),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "alpha/beta", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /beta");
    }

    #[test]
    fn a_controller_extends_a_base_class_that_implements_the_interface() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            r#"@RestController
@RequestMapping("/admin")
class OrderController extends BaseController {
    @Override
    public Object get(Long id) { return null; }
}"#,
        );
        host.add_file(
            "src/BaseController.java",
            r#"class BaseController implements OrderApi {
    public Object get(Long id) { return null; }
}"#,
        );
        host.add_file(
            "src/OrderApi.java",
            r#"interface OrderApi {
    @GetMapping("/orders/{id}")
    Object get(Long id);
}"#,
        );
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "admin" | "orders" => search_hits(&[
                    "src/OrderController.java",
                    "src/BaseController.java",
                    "src/OrderApi.java",
                ]),
                "class BaseController" => search_hit("src/BaseController.java"),
                "interface OrderApi" => search_hit("src/OrderApi.java"),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "orders/42", 20, &host.invocation()).unwrap();
        let descriptions: Vec<&str> = page
            .items
            .iter()
            .filter_map(|item| item.description.as_deref())
            .collect();
        assert_eq!(page.items.len(), 2, "{:?}", page.items);
        assert!(page.items.iter().any(|item| item.title == "GET /admin/orders/{id}"));
        assert!(page.items.iter().any(|item| item.title == "GET /orders/{id}"));
        assert!(descriptions.iter().any(|text| text.contains("OrderController.get")));
        assert!(descriptions.iter().any(|text| text.contains("BaseController.get")));
        assert!(!descriptions.iter().any(|text| text.contains("OrderApi.get")));
    }

    #[test]
    fn a_base_class_interface_mapping_is_found_when_the_base_file_is_not_a_candidate() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            r#"@RestController
@RequestMapping("/admin")
class OrderController extends BaseController {
    @Override
    public Object get(Long id) { return null; }
}"#,
        );
        host.add_file(
            "src/BaseController.java",
            r#"class BaseController implements OrderApi {
    public Object get(Long id) { return null; }
}"#,
        );
        host.add_file(
            "src/OrderApi.java",
            r#"interface OrderApi {
    @GetMapping("/orders/{id}")
    Object get(Long id);
}"#,
        );
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "admin" => search_hit("src/OrderController.java"),
                "class BaseController" => search_hit("src/BaseController.java"),
                "interface OrderApi" => search_hit("src/OrderApi.java"),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "admin", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /admin/orders/{id}");
        assert!(
            page.items[0].description.as_deref().unwrap_or("").contains("via OrderApi"),
            "{:?}",
            page.items[0]
        );
    }

    #[test]
    fn an_interface_row_stays_when_no_combined_route_is_produced() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            r#"@RestController
@RequestMapping("/admin")
class OrderController extends BaseController {
}"#,
        );
        host.add_file(
            "src/BaseController.java",
            r#"class BaseController implements OrderApi {
}"#,
        );
        host.add_file(
            "src/OrderApi.java",
            r#"interface OrderApi {
    @GetMapping("/orders/{id}")
    Object get(Long id);
}"#,
        );
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "orders" => search_hits(&[
                    "src/OrderController.java",
                    "src/BaseController.java",
                    "src/OrderApi.java",
                ]),
                "class BaseController" => search_hit("src/BaseController.java"),
                "interface OrderApi" => search_hit("src/OrderApi.java"),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "orders/42", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /orders/{id}");
        assert!(
            page.items[0].description.as_deref().unwrap_or("").contains("OrderApi.get"),
            "{:?}",
            page.items[0]
        );
    }

    #[test]
    fn a_missing_base_class_leaves_the_interface_row() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            r#"@RestController
@RequestMapping("/admin")
class OrderController extends MissingBase {
    public Object get(Long id) { return null; }
}"#,
        );
        host.add_file(
            "src/OrderApi.java",
            r#"interface OrderApi {
    @GetMapping("/orders/{id}")
    Object get(Long id);
}"#,
        );
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "orders" => search_hits(&["src/OrderController.java", "src/OrderApi.java"]),
                "interface OrderApi" => search_hit("src/OrderApi.java"),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "orders/42", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /orders/{id}");
        assert!(
            page.items[0].description.as_deref().unwrap_or("").contains("OrderApi.get"),
            "{:?}",
            page.items[0]
        );
    }

    #[test]
    fn a_constant_declared_once_in_another_file_is_resolved() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            "@RestController\nclass OrderController {\n    @GetMapping(PREFIX + \"/orders\")\n    public void orders() {}\n}",
        );
        host.add_file(
            "src/ApiPaths.java",
            "class ApiPaths {\n    public static final String PREFIX = \"/api\";\n}",
        );
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "PREFIX =" => search_hit("src/ApiPaths.java"),
                "orders" => search_hit("src/OrderController.java"),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "orders", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /api/orders");
    }

    #[test]
    fn a_constant_declared_in_two_files_stays_unresolved() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            "@RestController\nclass OrderController {\n    @GetMapping(PREFIX + \"/orders\")\n    public void orders() {}\n}",
        );
        host.add_file("src/APaths.java", "class APaths {\n    public static final String PREFIX = \"/a\";\n}");
        host.add_file("src/BPaths.java", "class BPaths {\n    public static final String PREFIX = \"/b\";\n}");
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "PREFIX =" => search_hits(&["src/APaths.java", "src/BPaths.java"]),
                "orders" => search_hit("src/OrderController.java"),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "orders", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /orders");
    }

    #[test]
    fn a_nonliteral_declaration_counts_against_a_literal_one() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            "@RestController\nclass OrderController {\n    @GetMapping(PREFIX + \"/orders\")\n    public void orders() {}\n}",
        );
        host.add_file(
            "src/APaths.java",
            "class APaths {\n    public static final String PREFIX = Other.VALUE;\n}",
        );
        host.add_file(
            "src/BPaths.java",
            "class BPaths {\n    public static final String PREFIX = \"/api\";\n}",
        );
        host.on_search(|q, _| {
            Ok(match q.pattern.as_str() {
                "PREFIX =" => search_hits(&["src/APaths.java", "src/BPaths.java"]),
                "orders" => search_hit("src/OrderController.java"),
                _ => TextSearch::default(),
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "orders", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /orders");
    }

    #[test]
    fn a_same_file_constant_is_not_looked_up_in_the_project() {
        use openidea_plugin::TextSearch;
        use std::cell::RefCell;
        use std::rc::Rc;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            "@RestController\nclass OrderController {\n    public static final String PREFIX = \"/local\";\n    @GetMapping(PREFIX + \"/orders\")\n    public void orders() {}\n}",
        );
        host.add_file(
            "src/ApiPaths.java",
            "class ApiPaths {\n    public static final String PREFIX = \"/api\";\n}",
        );
        let patterns = Rc::new(RefCell::new(Vec::new()));
        let seen = patterns.clone();
        host.on_search(move |q, _| {
            seen.borrow_mut().push(q.pattern.clone());
            Ok(if q.pattern == "orders" {
                search_hit("src/OrderController.java")
            } else {
                TextSearch::default()
            })
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "orders", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /local/orders");
        assert!(
            !patterns.borrow().iter().any(|pattern| pattern == "PREFIX ="),
            "{:?}",
            patterns.borrow()
        );
    }

    fn controller_with(path: &str, handler: &str) -> String {
        format!(
            "@RestController\nclass OrderController {{\n    @GetMapping(\"{path}\")\n    public void {handler}() {{}}\n}}"
        )
    }

    #[test]
    fn a_second_search_reuses_the_cached_parse() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file("src/OrderController.java", &controller_with("/api/orders", "orders"));
        host.on_search(|q, _| {
            Ok(if q.pattern == "orders" {
                search_hit("src/OrderController.java")
            } else {
                TextSearch::default()
            })
        });

        let mut plugin = Main::default();
        let first = plugin.search("routes", "orders", 20, &host.invocation()).unwrap();
        assert_eq!(first.items.len(), 1, "{:?}", first.items);
        assert_eq!(first.items[0].title, "GET /api/orders");

        host.add_file("src/OrderController.java", &controller_with("/api/refunds", "refunds"));
        let second = plugin.search("routes", "orders", 20, &host.invocation()).unwrap();
        assert_eq!(second.items.len(), 1, "{:?}", second.items);
        assert_eq!(second.items[0].title, "GET /api/orders");
    }

    #[test]
    fn a_file_change_event_rebuilds_the_project_cache() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file("src/OrderController.java", &controller_with("/api/orders", "orders"));
        host.on_search(|q, _| {
            Ok(if matches!(q.pattern.as_str(), "orders" | "refunds") {
                search_hit("src/OrderController.java")
            } else {
                TextSearch::default()
            })
        });

        let mut plugin = Main::default();
        let first = plugin.search("routes", "orders", 20, &host.invocation()).unwrap();
        assert_eq!(first.items.len(), 1, "{:?}", first.items);
        assert_eq!(first.items[0].title, "GET /api/orders");

        host.add_file("src/OrderController.java", &controller_with("/api/refunds", "refunds"));
        plugin.handle_events(
            &[Event::FilesChanged(openidea_plugin::FilesChanged {
                project: Some("/project".into()),
                modified: vec!["src/OrderController.java".into()],
                ..Default::default()
            })],
            &host.invocation(),
        );

        let page = plugin.search("routes", "refunds", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "GET /api/refunds");

        let old = plugin.search("routes", "orders", 20, &host.invocation()).unwrap();
        assert!(old.items.is_empty(), "{:?}", old.items);
    }

    #[test]
    fn a_cold_instance_returns_the_same_results() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file("src/OrderController.java", &controller_with("/api/orders", "orders"));
        host.on_search(|q, _| {
            Ok(if q.pattern == "orders" {
                search_hit("src/OrderController.java")
            } else {
                TextSearch::default()
            })
        });

        let mut warm = Main::default();
        let first = warm.search("routes", "orders", 20, &host.invocation()).unwrap();
        let mut cold = Main::default();
        let second = cold.search("routes", "orders", 20, &host.invocation()).unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn activation_subscribes_to_file_changes() {
        use openidea_plugin::EventKind;

        let host = openidea_plugin::mock::MockHost::install();
        let mut plugin = Main::default();
        plugin.activate(&host.context("restful-toolkit.variable-routes")).unwrap();
        assert!(host.subscriptions().contains(&EventKind::FilesChanged));
    }

    #[test]
    fn a_dotted_handler_query_finds_the_route() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/OrderController.java",
            "@RestController\nclass OrderController {\n    @PostMapping(\"/list-orders\")\n    public Object listOrders() { return null; }\n}",
        );
        host.on_search(|query, _| {
            Ok(if query.pattern == "OrderController" || query.pattern == "listOrders" {
                search_hit("src/OrderController.java")
            } else {
                TextSearch::default()
            })
        });

        let mut plugin = Main::default();
        let page = plugin
            .search("routes", "OrderController.listOrders", 20, &host.invocation())
            .unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "POST /list-orders");
        assert_eq!(
            page.items[0].description.as_deref(),
            Some("OrderController.listOrders · src/OrderController.java:3")
        );
    }

    #[test]
    fn all_candidate_masks_are_searched() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/FooController.java",
            "@RestController\nclass FooController {\n    @GetMapping(\"/foo\")\n    public void foo() {}\n}",
        );
        host.add_file(
            "src/BarApi.java",
            "@RestController\n@RequestMapping(\"/audit\")\nclass BarApi {\n    @PostMapping(\"/callback\")\n    public void callback() {}\n}",
        );
        host.on_search(|query, _| {
            let all = query.include.iter().any(|masks| {
                masks.contains("*Controller.java")
                    && masks.contains("*Api.java")
                    && masks.contains("*Client.java")
            });
            Ok(if all {
                search_hits(&["src/FooController.java", "src/BarApi.java"])
            } else {
                TextSearch::default()
            })
        });

        let mut plugin = Main::default();
        let page = plugin
            .search("routes", "audit/callback", 20, &host.invocation())
            .unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert_eq!(page.items[0].title, "POST /audit/callback");
    }

    #[test]
    fn reaching_the_candidate_cap_sets_has_more() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        let mut paths = Vec::new();
        for index in 0..=MAX_FILES {
            let path = format!("src/File{index}Controller.java");
            host.add_file(&path, "@RestController\nclass FileController {\n    @GetMapping(\"/x\")\n    public void x() {}\n}");
            paths.push(path);
        }
        host.on_search(move |query, _| {
            if query.pattern == "zzz" {
                let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
                Ok(search_hits(&refs))
            } else {
                Ok(TextSearch::default())
            }
        });

        let mut plugin = Main::default();
        let page = plugin
            .search("routes", "zzz/yyy", 20, &host.invocation())
            .unwrap();
        assert!(page.items.is_empty());
        assert!(page.has_more);
    }

    #[test]
    fn a_search_hit_limit_sets_has_more() {
        use openidea_plugin::TextSearch;

        let host = openidea_plugin::mock::MockHost::install();
        host.add_file(
            "src/PingController.java",
            "@RestController\nclass PingController {\n    @GetMapping(\"/ping\")\n    public void ping() {}\n}",
        );
        host.on_search(|query, _| {
            if query.pattern == "ping" {
                let mut hit = search_hit("src/PingController.java");
                hit.limit_hit = true;
                Ok(hit)
            } else {
                Ok(TextSearch::default())
            }
        });

        let mut plugin = Main::default();
        let page = plugin.search("routes", "ping", 20, &host.invocation()).unwrap();
        assert_eq!(page.items.len(), 1, "{:?}", page.items);
        assert!(page.has_more);
    }
}
