# ServerAnythingYouWant

Turn a device you already own into a home server, instead of renting one.

> **Status: early development.** It can check a Linux device and run a website or
> app that only your own devices can open. Sharing it with others comes later. See the
> [roadmap](docs/ROADMAP.md).

The plan is simple to use: scan the device, choose how much RAM to give, pick a
website folder or app, and get a link. Servers start private, and traffic between
your devices is encrypted.

## Install it

It runs on Debian 13, Ubuntu 24.04 and later, on x86-64 and ARM64. There is no download
yet, so you build the package yourself. That takes a few minutes, and needs
[Rust](https://rustup.rs) and these:

```bash
sudo apt install build-essential dpkg-dev python3
```

```bash
packaging/build.sh
```

At the end it says where the package is. Install that one, for example:

```bash
sudo apt install ./target/package/sayw_0.1.0_amd64.deb
```

## Open the dashboard

Choose ServerAnythingYouWant from your apps, or run this:

```bash
sayw open
```

Your browser opens with a picture of this device's RAM. Drag the edge to choose how
much a server gets, choose a website folder or an app, and start it. Switches turn
servers on and off.

Only you can use it, and only on this device. The link works once. The dashboard
closes by itself 15 minutes after you close its page, and your servers keep running.

Everything below works without the dashboard too.

## Check a device

This only reads information and changes nothing:

```bash
sayw scan
```

It shows the most RAM the device can safely give to a server, and holds back enough
for the system and your other apps. Add `--json` for exact figures.

## Run a website

Pick a name, a folder that has an `index.html`, and the most RAM it may use:

```bash
sayw run my-site ~/my-site --ram 128MB
```

It prints an address that opens on this device only. 128 MB is plenty for most
websites. If a server goes over its limit, Linux stops that server and nothing else.

`sayw list` shows your servers, and `stop`, `start` and `remove` take a name. To give a
stopped server more, use `sayw start my-site --ram 256MB`. Removing a server never
deletes your website.

Hidden files, private keys and links inside the folder are never sent to visitors.

## Keep servers on

Servers stop when you log out, and start again when you log in. To keep them on, and to
start them with the device, tick "Keep servers on when you log out" in the dashboard. Or
run this:

```bash
sayw always-on on
```

Linux then also keeps your other background programs running. `sayw always-on off` goes
back.

## Run an app

Apps run from container images. They need Podman 5 or later, which Debian 13 and Ubuntu
26.04 have. It is installed along with the package.

```bash
sayw run my-app --app IMAGE --ram 256MB
```

Replace `IMAGE` with the address of a container image. An app can use the internet, but
it can't reach your router or other devices at home. If that can't be guaranteed, the
app doesn't start. For now:

- Files an app saves are lost when it stops.
- The app must be a web app, and its image must work without administrator rights and
  with a read-only system. Look for "unprivileged" or "rootless" versions.

## Pair your devices

Paired devices can open each other's servers, and no other device can. Everything that
they send each other is encrypted. Both need this program, and both must be in the same
home network, or in the same private one, such as [Tailscale](https://tailscale.com).

In the dashboard, press "Pair a device" on both. Or run this on one of them:

```bash
sayw pair
```

It shows a command for the other device. That one shows a number, which you type on the
first device. Then you agree on the second one as well. Never do that for someone who
asks you to: a paired device can open all your servers.

`sayw devices` lists your paired devices and the addresses of their servers. `sayw bench`
measures the connection to a device, and `sayw unpair` removes one and cuts it off at
once.

If a device can't be reached, a firewall may be in the way. It has to let in UDP ports
8700 to 8799 from the other device. Nothing has to be changed on your router.

## Update or remove it

Installing a newer package moves your websites to it at once. Apps keep running as they
are, because stopping one loses its files. Stop and start them when it suits you.

```bash
sudo apt remove sayw
```

This stops your servers. Your websites stay, and so do your settings in
`~/.local/state/sayw`. If you install the package again, your servers start again.

Run `sayw always-on off` first if you had turned that on. It is a setting of Linux, so
it would stay on for your other programs.

## Develop

You need [Rust](https://rustup.rs). The right version installs itself from
`rust-toolchain.toml`. To try something without installing it, put
`cargo run --release -p sayw --` in place of `sayw`.

```bash
git config core.hooksPath .githooks
```

```bash
cargo test --workspace
```

Some tests run only when asked. These need Podman, `busybox-static` and `tcpdump`. They
run real containers, and build a home network of their own inside this device:

```bash
cargo test -p sayw --test apps --test dashboard --test devices --test network --test restart -- --ignored
```

This one uses the dashboard in Firefox, and needs `geckodriver`:

```bash
cargo test -p sayw --test browser -- --ignored
```

The page's own tests need Node, but no packages:

```bash
node --test ui/words.test.js
```

This makes up millions of web requests, pairing codes and messages, and looks for one that
breaks a promise. It needs a C++ compiler, and takes five minutes after the first build:

```bash
fuzz/run.sh
```

`packaging/test.sh` installs, upgrades and removes the package. It changes the whole
computer, so run it only on one that you throw away afterwards. CI does that.

The hook checks formatting and looks for secrets before each commit. It needs
[gitleaks](https://github.com/gitleaks/gitleaks). CI also runs strict lints,
[cargo-deny](https://github.com/EmbarkStudios/cargo-deny) and CodeQL.

## Security

Please report vulnerabilities privately. See [SECURITY.md](SECURITY.md) and the
[threat model](docs/THREAT_MODEL.md).

## Licence

[Apache-2.0](LICENSE)
