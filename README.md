# ServerAnythingYouWant

Turn a device you already own into a home server, instead of renting one.

> **Status: early development.** There is nothing to install yet. See the
> [roadmap](docs/ROADMAP.md).

The plan is simple to use: scan the device, choose how much RAM to give, pick a
website folder or app, and get a link. Servers start private, and traffic between
your devices is encrypted.

## Develop

You need [Rust](https://rustup.rs). The right version installs itself from
`rust-toolchain.toml`.

```bash
git config core.hooksPath .githooks
```

```bash
cargo test --workspace
```

The hook checks formatting and looks for secrets before each commit. It needs
[gitleaks](https://github.com/gitleaks/gitleaks). CI also runs strict lints,
[cargo-deny](https://github.com/EmbarkStudios/cargo-deny) and CodeQL.

## Security

Please report vulnerabilities privately. See [SECURITY.md](SECURITY.md) and the
[threat model](docs/THREAT_MODEL.md).

## Licence

[Apache-2.0](LICENSE)
