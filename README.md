# ServerAnythingYouWant

Turn a device you already own into a home server, instead of renting one.

> **Status: early development.** It can check what a Linux device could host, but it
> can't run a server yet. See the [roadmap](docs/ROADMAP.md).

The plan is simple to use: scan the device, choose how much RAM to give, pick a
website folder or app, and get a link. Servers start private, and traffic between
your devices is encrypted.

## Check a device

This only reads information and changes nothing:

```bash
cargo run --release -p sayw -- scan
```

It shows the most RAM the device can safely give to a server, and holds back enough
for the system and your other apps. Add `--json` for exact figures.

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
