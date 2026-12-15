//! Request-path matching for endpoint search.
//!
//! A mapping pattern and a typed request differ in three ways, and this module
//! absorbs all of them:
//!
//! * `{name}` (or `*`) stands for exactly one segment of the request;
//! * `**` stands for zero or more segments;
//! * one side may start with segments the other does not name — a servlet
//!   context path on the request (`/gateway/api/orders/42/items` answering
//!   `@RequestMapping("/api/orders/{orderId}/items")`), or a partial path on the query
//!   (`orders/42/items` answering
//!   `/api/orders/{orderId}/items`).

/// The non-empty segments of a path: `/a/b/` becomes `["a", "b"]`.
pub(crate) fn segments(path: &str) -> Vec<&str> {
    path.split('/').filter(|part| !part.is_empty()).collect()
}

fn is_variable(pattern: &str) -> bool {
    pattern == "*" || (pattern.starts_with('{') && pattern.ends_with('}'))
}

fn same(actual: &str, pattern: &str) -> bool {
    is_variable(pattern) || actual.eq_ignore_ascii_case(pattern)
}

fn reach(request: &[&str], pattern: &[&str]) -> bool {
    if pattern.is_empty() {
        return request.is_empty();
    }
    if pattern[0] == "**" {
        return (0..=request.len()).any(|skip| reach(&request[skip..], &pattern[1..]));
    }
    request
        .split_first()
        .map(|(first, rest)| same(first, pattern[0]) && reach(rest, &pattern[1..]))
        .unwrap_or(false)
}

/// Whether the typed `request` reaches the mapping `pattern`.
///
/// The request may carry leading context-path segments, and the query may name
/// only the tail of the mapping — but the tail must start at a literal segment,
/// otherwise a one-word query would reach every mapping that ends in `{var}`.
pub(crate) fn reaches(request: &str, pattern: &str) -> bool {
    let want = segments(request);
    let have = segments(pattern);
    if reach(&want, &have) {
        return true;
    }
    if (1..want.len()).any(|skip| reach(&want[skip..], &have)) {
        return true;
    }
    let first = want.first().copied().unwrap_or("");
    (1..have.len()).any(|skip| {
        !is_variable(have[skip]) && same(first, have[skip]) && reach(&want, &have[skip..])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_variable_matches_one_concrete_segment() {
        assert!(reaches(
            "/api/orders/42/items",
            "/api/orders/{orderId}/items",
        ));
        assert!(!reaches(
            "/api/orders/42/extra/items",
            "/api/orders/{orderId}/items",
        ));
    }

    #[test]
    fn a_context_path_in_front_is_ignored() {
        assert!(reaches(
            "/gateway/api/orders/42/items",
            "/api/orders/{orderId}/items",
        ));
    }

    #[test]
    fn a_partial_query_matches_a_full_path() {
        assert!(reaches(
            "orders/42/items",
            "/api/orders/{orderId}/items",
        ));
    }

    #[test]
    fn literal_names_are_case_insensitive_and_wildcards_work() {
        assert!(reaches("/API/Orders", "/api/orders"));
        assert!(reaches("/a/b/c/d", "/a/**/d"));
        assert!(reaches("/a/d", "/a/**/d"));
        assert!(!reaches("/a/b", "/a/{one}/{two}"));
    }
}
