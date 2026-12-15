# Variable Routes

A 0.1.0 OpenIDEA plugin that adds an **Endpoints (vars)** tab to Search Everywhere.
It exists because the IDE's own Endpoints tab matches paths literally: searching
`orders/42/items` does not find a mapping written as
`/api/orders/{orderId}/items`.

This plugin treats `{var}` and `*` as one concrete segment and `**` as any number of
segments. It also ignores a context path in front of the request and the leading
segments of a partial query, so `GET orders/42/items` finds the mapping above.

## Behaviour

- The query is split into its literal segments (at least three characters, no `{` or `*`).
  The two longest are looked up with the IDE's Find in Files, restricted to
  `*Controller.java`, `*Api.java`, and `*Client.java` (with an unmasked fallback),
  and only the matching files are read and parsed. A search never
  builds a repository-wide index: the IDE allows a search provider two seconds per call,
  so reading stops after 1.5 seconds (or 400 files) and `has_more` is set.
- A leading HTTP method (`GET /a/b`, `POST /user/{id}`) filters by method.
- When a controller has no class-level mapping of its own, the first mapping found on an
  interface it implements or extends is used, up to two levels, in the same file or
  elsewhere in the project. A base class's parents are followed the same way.
- A controller method without a mapping annotation uses the mapping of the interface
  method with the same name and parameter types, in `implements`/`extends` source order.
  Its own annotation wins. The lookup also follows class superclasses. When the
  interface is also a candidate, its row is hidden only once a route actually produced
  from that interface replaces it; a method path identical to another path is kept once.
  The result records the interface that supplied the mapping.
- A path constant not declared in the controller's file is resolved when exactly one
  project file declares it as `NAME = "value"`. Same-file declarations win; two matching
  files stay unresolved rather than guessing.
- Parsed files are cached per project root for the plugin instance's lifetime. A
  `files-changed` event clears that root's cache, so edits are picked up on the next
  search; a fresh instance rebuilds on demand.
- Results are ranked: exact path, path suffix, variable match, substring, handler name.
- An empty query returns an empty page; type at least one literal segment.

## Build

```sh
export PATH="$HOME/.cargo/bin:/opt/homebrew/opt/rustup/bin:$PATH"
openidea-plugin build     # writes dist/plugin.wasm and validates the package
openidea-plugin pack --out dist/restful-toolkit.variable-routes-0.1.0.oiplugin
openidea-plugin check     # prints the manifest summary
```

To install the package in OpenIDEA, open **Settings › Plugins**, use the gear menu
and choose **Install Plugin from Package File…**, then reload plugins.

Load it during development with `openidea-plugin link <this folder>` and then
**Settings › Plugins → Reload Plugins** in the IDE. Remove it with
`openidea-plugin unlink <this folder>`.

## Tests

```sh
cargo test        # scanner and matcher unit tests, no IDE required
```

## Limits

- Variables are matched as one segment; a `{var}` never spans a `/`.
- Path constants declared outside the project (for example in a jar) cannot be resolved.
  The constant is skipped and the literals on both sides are joined, so the full path
  stays searchable; a constant at the start or end just leaves the other side.
- Only Java source files are scanned.

## Privacy

The plugin reads Java source files in the open project and observes file-change
events. It does not access the network or collect telemetry.

## Disclaimer

This is an unofficial plugin. It is not affiliated with, endorsed by, or sponsored by
the OpenIDEA project or the Spring project.

## License

Apache License 2.0. The full license text is in the repository root `LICENSE` file and
at <https://www.apache.org/licenses/LICENSE-2.0>. See `NOTICE` for attribution.
