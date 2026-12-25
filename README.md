# ServerAnythingYouWant

Turn a device you already own into a home server, instead of renting one.

> **Status: early development.** It can check a Linux device and run a website or app.
> Your own devices can open it, and everyone else too once you make it public. There is
> no release yet. See the [roadmap](docs/ROADMAP.md).

The plan is simple to use: scan the device, choose how much RAM to give, pick a
website folder or app, and get a link. Servers start private, and whoever opens one from
another device does so over an encrypted connection.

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
deletes your website's folder.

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

Popular apps go by a short name. This lists them, each with an amount of RAM that suits it:

```bash
sayw apps
```

To run one, give it a name of your own, which becomes part of its address:

```bash
sayw run passwords --app vaultwarden --ram 256MB
```

In many apps, the first account is the administrator. So create yours right away, and in
any case before you make the app public.

An app can use the internet, but it can't reach your router or other devices at home. If
that can't be guaranteed, the app doesn't start.

### Run any other app

```bash
sayw run my-app --app IMAGE --ram 256MB
```

Replace `IMAGE` with the address of a container image. For now, the app must be a web app.
It gets no administrator rights, and it can only write to the folders that it keeps. Look
for "unprivileged" or "rootless" versions. Many others work too, if you
[say how to run them](#say-how-to-run-an-app).

An app keeps the files in folders that its image declares as volumes. All others are lost
when it stops. To keep another folder, add `--keep` and its path in the app:

```bash
sayw run my-app --app IMAGE --keep /data --ram 256MB
```

Removing the app deletes its files, so `sayw remove` asks you first. Until then, Podman
holds them, in one volume for each folder. Don't run `podman volume prune` while an app is
off, because that deletes its files too.

### Say how to run an app

Most images explain how to run them with Docker. This is how you say the same here:

| Docker | `sayw run` | What it does |
|---|---|---|
| `-p 8080:80` | `--app-port 80` | The app listens on this port. Its address on your device is chosen for you. |
| `-v data:/data` | `--keep /data` | The files in this folder stay when the app stops. |
| `--tmpfs /cache` | `--temp /cache` | The app may write to this folder, but the files are lost when it stops. |
| `-e TITLE="My app"` | `--set TITLE="My app"` | A setting. The app's documentation lists them. |
| `--user 1000` | `--user 1000` | The app runs as another user of its image. This often helps if an image expects administrator rights. |
| `IMAGE serve` | `-- serve`, at the end | What the program in the image is told when it starts. |

Leave out the value of a password, as in `--set PASSWORD`. You then type it when you are asked,
and it doesn't end up in the history of your terminal.

Later, `sayw update my-app --set NAME=VALUE` changes a setting, and `--unset NAME` takes it back.

You can say the same about an app with a short name. What you say counts more than what is
usual for it.

Settings are saved on the device that runs the app. Only your account can read them there, but
they aren't encrypted.

### Update an app

Nothing tells you when an app has a newer version, so look for one now and then. Old versions
may have known security holes, which matters most if the app is public.

```bash
sayw update my-app
```

This downloads the newest version of the image and starts it. The files that the app keeps
stay. If the new version doesn't start, the old one runs again. It may then find files that
the new version has changed, so [make a copy](#copy-the-files-of-an-app) first.

If the name of the image has a version number in it, say which one you want:
`sayw update my-app --app IMAGE:1.2`. This is also how to add a folder with `--keep`, or
to change the port with `--app-port`.

### Copy the files of an app

To make a copy, stop the app and run this for each folder. The first one that `sayw start`
lists has the number 1:

```bash
podman volume export sayw.files-my-app.1 --output my-app.tar
```

To go back to that copy, stop the app and run:

```bash
podman volume rm sayw.files-my-app.1
podman volume create sayw.files-my-app.1
podman volume import sayw.files-my-app.1 my-app.tar
```

## Pair your devices

Paired devices can open each other's servers, and no other device can. Everything that
they send each other is encrypted. Both need this program, and both must be in the same
home network, or in the same private one, such as [Tailscale](https://tailscale.com).

In the dashboard, press "Pair a device" on both. Or run this on one of them:

```bash
sayw pair
```

It shows a command for the other device, and a QR code for the
[app on a phone](#host-websites-on-an-android-phone). The other device shows a number, which you
type on the first one. Then you agree on the second one as well. Never do that for someone who
asks you to: a paired device can open all your servers.

`sayw devices` lists your paired devices and the addresses of their servers. `sayw bench`
measures the connection to a device, and `sayw unpair` removes one and cuts it off at
once.

If a device can't be reached, a firewall may be in the way. It has to let in UDP ports
8700 to 8799 from the other device. Nothing has to be changed on your router.

## Run servers on another device

Your laptop can run its servers on another device, such as a board without a screen. For a
new board, [`sayw setup`](#set-up-a-board) prepares all of this. Otherwise, pair the two
first. Then allow it on that board, with the name of the laptop:

```bash
sayw grant my-laptop
```

From then on, the laptop's commands take `--on` and the name of the board:

```bash
sayw run my-site ~/my-site --ram 128MB --on my-board
```

This copies the website to the board and runs it there, so you can turn the laptop off.
The other commands for servers take `--on` as well. After you have changed your website,
copy it again:

```bash
sayw update my-site ~/my-site --on my-board
```

Hidden files, private keys and links stay on the laptop. Removing the server also deletes
the copy on the board, so `sayw remove` asks you first.

Allow this only for your own devices. Whoever uses `my-laptop` can then run any app on
`my-board`, and replace its servers, remove them or make them public. They can't read its
other files or pair more devices. `sayw revoke my-laptop` takes the right back at once.

## Set up a board

A small board can be a home server without a screen or a keyboard. Your laptop sets it up.
This is experimental: it works with a virtual board, but nobody has tried it on a real one
yet.

For an Arduino UNO Q, install the tool that talks to it over USB, and connect the board to
the laptop:

```bash
sudo apt install adb
```

Then run this with a package for the board. The UNO Q needs the one for ARM64:

```bash
sayw setup --package sayw_0.1.0_arm64.deb
```

It asks you for a password for the board, and for your Wi-Fi. Then it installs the program
there and pairs the board with the laptop, which can run servers on it from now on. Nothing
on the board is erased.

Any other board needs Debian 13, Raspberry Pi OS 13 or Ubuntu 24.04, or later versions. Say
how you sign in to it over SSH:

```bash
sayw setup pi@raspberrypi.local --package sayw_0.1.0_arm64.deb
```

You can repeat this at any time, for example to install a newer version. Until there is a
release, you can build the package on a device with the same kind of processor. Or sign in
to GitHub and download it from the latest
[run of the checks](https://github.com/Rellebruhh/ServerAnythingYouWant/actions/workflows/ci.yml?query=branch%3Amain).

## Host websites on an Android phone

A phone that you no longer use can host websites with its screen off. It needs Android 8 or
later, and a 64-bit system, which most phones since 2017 have. This is experimental: it works in
emulators, but nobody has tried it on a real phone yet. Apps from container images and public
links don't work there.

There is no release yet. On the phone, sign in to GitHub and download `sayw.apk` from the latest
[run of the checks](https://github.com/Rellebruhh/ServerAnythingYouWant/actions/workflows/ci.yml?query=branch%3Amain),
then open it. Android asks whether the app that you open it with may install others. Each of these
builds has a key of its own, so remove the old one before you install a newer one. That also
deletes its servers.

1. Press "New server", select the directory of your website and how much RAM it may use, and press
   "Deploy".
2. Allow background use when the app asks. Otherwise, Android stops the servers after a while.
3. Press "Pair device". On your computer, run `sayw pair`, scan its code with the phone, and type
   the number from the phone on the computer.

`sayw devices` on the computer then shows the address of the website. If you let the computer
manage the phone, it can also [run servers there](#run-servers-on-another-device).

Servers pause when the battery is too hot or nearly empty. Keep the phone cool, and turn on its
limit for charging if it has one. Never use a phone with a swollen battery.

## Make a server public

Anyone on the internet can open a public server. For that, this program uses
[Tailscale Funnel](https://tailscale.com/kb/1223/funnel) and your own Tailscale account.
A free one is enough. It needs Podman 5 or later, as apps do.

```bash
sayw publish my-site
```

Type the name of the server to confirm it, then open the link that appears and sign in.
The first time, Tailscale also asks you to allow public links. At the end you get an
address such as `https://my-site.tail1234.ts.net`, which can take up to 10 minutes to work
everywhere. For a server on [another device](#run-servers-on-another-device), add `--on`
and the name of that device. You still do all of this on the device in front of you.

Everything else stays private: your other servers, the dashboard and your home network.
But expect strangers. The address is listed in public certificate records, so publish only
what everyone may see. If an app is only for some people, it needs a login of its own.

If you already use Tailscale for other devices, sign in with a second free account here.
Then nobody can get from a public server to those devices, even if they broke into its
Tailscale.

`sayw list` shows the address, and `sayw unpublish my-site` makes the server private again.
If you publish it again later, it keeps its address. Removing the server deletes the key
for it. It then still appears in the list of
[your machines at Tailscale](https://login.tailscale.com/admin/machines), where you can
delete it.

After 180 days, Tailscale wants you to sign in again, and your server is private until you
do. Run `sayw publish my-site` for that. To avoid it, choose "Disable key expiry" for the
server in the same list.

## Update or remove it

Installing a newer package moves your websites and public links to it at once. Apps keep
running as they are, because one may lose files when it stops. Stop and start them when it
suits you.

```bash
sudo apt remove sayw
```

This stops your servers. Your websites stay, and so do the files of your apps and your
settings in `~/.local/state/sayw`. If you install the package again, your servers start
again.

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

The app for phones needs the Android SDK with its NDK, and Kotlin. This builds it for real phones
and for emulators, and the test uses it on an emulator that is running:

```bash
rustup target add aarch64-linux-android x86_64-linux-android
export $(android/compilers.sh)
android/app/build.sh sayw.apk
android/app/test.py sayw.apk target/debug/sayw pictures
```

Some tests run only when asked. These need Podman, `busybox-static` and `tcpdump`. They
run real containers, and build a home network of their own inside this device:

```bash
cargo test -p sayw --test apps --test dashboard --test devices --test manage --test network --test public --test restart -- --ignored
```

This one downloads the real Tailscale, and asks it for a page to sign in, but nobody does:

```bash
cargo test -p sayw --test tailscale -- --ignored
```

This one uses the dashboard in Firefox, and needs `geckodriver`:

```bash
cargo test -p sayw --test browser -- --ignored
```

The page's own tests need Node, but no packages:

```bash
node --test ui/words.test.js
```

This makes up millions of web requests, uploads, pairing codes and messages, and looks for
one that breaks a promise. It needs a C++ compiler, and takes eight minutes after the first
build:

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
