# OpenIDEA RESTful Toolkit

This repository contains **Variable Routes**, an OpenIDEA plugin that adds an
**Endpoints (vars)** tab to Search Everywhere for Java Spring projects. It finds
endpoints even when the search query names concrete values for `{var}` path segments.

## Features

- Parses Spring mapping annotations from Java source files in the open project.
- Treats `{var}` and `*` as one concrete segment and `**` as any number of segments.
- Ignores a context-path prefix in the request and leading segments in a partial query.
- Resolves inherited mappings and path constants declared inside the project.
- Ranks exact paths, suffixes, variable matches, substrings, and handler names.

See [variable-routes/README.md](variable-routes/README.md) for the full behaviour and limits.

## Install

### From a plugin package

1. Open **Settings › Plugins** in OpenIDEA.
2. Open the gear menu and choose **Install Plugin from Package File…**.
3. Select the `.oiplugin` file and reload plugins.

### From source

The build requires the Rust toolchain, the `wasm32-wasip2` target, and the
`openidea-plugin` CLI.

```sh
rustup target add wasm32-wasip2
cd variable-routes
openidea-plugin build
openidea-plugin pack --out dist/restful-toolkit.variable-routes-0.1.0.oiplugin
```

For development, run `openidea-plugin link .`, then use **Settings › Plugins →
Reload Plugins**. Remove the link with `openidea-plugin unlink .`.

## Tests

```sh
cd variable-routes
cargo test
```

## Privacy and permissions

- Manifest capabilities: `project.read` (read files in the open project) and
  `events` (observe editor, filesystem, and version control events).
- Parsing happens locally. The plugin does not send source code or search queries over
  the network and collects no telemetry.
- Parsed files are cached in memory per project root for the plugin instance and are
  cleared when files change.

## Third-party components

- OpenIDEA plugin SDK (`openidea-plugin`): Apache License 2.0.
- `serde` and `serde_json`: MIT or Apache License 2.0.

## Disclaimer

This is an unofficial community project. It is not affiliated with, endorsed by, or
sponsored by the OpenIDEA project or the Spring project. OpenIDEA and Spring are
trademarks of their respective owners.

## License

Licensed under the [Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE) for
attribution.
