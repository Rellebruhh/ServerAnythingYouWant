# ServerAnythingYouWant

Turn a device you already own into a home server, instead of renting one.

> **Status: early development.** It can check a Linux device and run a website or
> app that only the device itself can open. Sharing it with others comes later. See the
> [roadmap](docs/ROADMAP.md).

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

## Run a website

Pick a name, a folder that has an `index.html`, and the most RAM it may use:

```bash
cargo run --release -p sayw -- run my-site ~/my-site --ram 128MB
```

It prints an address that only this device can open. 128 MB is plenty for most
websites. If a server goes over its limit, Linux stops that server and nothing else.

`list` shows your servers, and `stop`, `start` and `remove` take a name. Removing a
server never deletes your website. For now, servers stop when you log out or restart.

Hidden files, private keys and links inside the folder are never sent to visitors.
This needs a Linux system with systemd 254 or later, such as Ubuntu 24.04 or Debian 13.

## Run an app

Apps run from container images. They need Podman 5 or later:

```bash
sudo apt install podman passt nftables
```

```bash
cargo run --release -p sayw -- run my-app --app IMAGE --ram 256MB
```

Replace `IMAGE` with the address of a container image. An app can use the internet, but it can't reach your router or other devices at home.
If that can't be guaranteed, the app doesn't start. For now:

- Files an app saves are lost when it stops.
- The app must be a web app, and its image must work without administrator rights and
  with a read-only system. Look for "unprivileged" or "rootless" versions.

## Develop

You need [Rust](https://rustup.rs). The right version installs itself from
`rust-toolchain.toml`.

```bash
git config core.hooksPath .githooks
```

```bash
cargo test --workspace
```

The tests for apps run real containers, so they run only when asked. They need Podman
and `busybox-static`:

```bash
cargo test -p sayw --test apps -- --ignored
```

The hook checks formatting and looks for secrets before each commit. It needs
[gitleaks](https://github.com/gitleaks/gitleaks). CI also runs strict lints,
[cargo-deny](https://github.com/EmbarkStudios/cargo-deny) and CodeQL.

## Security

Please report vulnerabilities privately. See [SECURITY.md](SECURITY.md) and the
[threat model](docs/THREAT_MODEL.md).

## Licence

[Apache-2.0](LICENSE)
