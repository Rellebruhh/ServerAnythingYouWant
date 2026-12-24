#!/usr/bin/env bash
# Installs, upgrades and removes the package the way people do. Checks that servers come
# back by themselves, and that nobody's files are touched.
#
# Usage: packaging/test.sh before-restart|after-restart PACKAGE NEWER_PACKAGE
#
# It adds an account and installs software, so it is only for computers that are thrown
# away afterwards. To say that this is one, set THROWAWAY=yes. With APPS=yes it also
# runs an app, which needs Podman 5.
set -euo pipefail

if [ "${THROWAWAY:-}" != yes ] || [ "$(id -u)" != 0 ]; then
    echo "This changes the whole computer. Read the beginning of $0 first." >&2
    exit 1
fi
part=$1 package=$(realpath "$2") newer=$(realpath "$3")
export DEBIAN_FRONTEND=noninteractive
cd /
person=tester
site=/home/$person/my-site

step() { printf '\n== %s\n' "$*"; }

# Waits until a command succeeds.
soon() {
    for _ in {1..300}; do
        if "$@" >/dev/null 2>&1; then return; fi
        sleep 0.2
    done
    echo "This never worked: $*" >&2
    "$@"
}

never() {
    if "$@" >/dev/null 2>&1; then
        echo "This shouldn't have worked: $*" >&2
        exit 1
    fi
}

# What the person types in a terminal.
as_person() {
    local folder
    folder=/run/user/$(id -u "$person")
    setpriv --reuid="$person" --regid="$person" --init-groups --reset-env \
        env XDG_RUNTIME_DIR="$folder" DBUS_SESSION_BUS_ADDRESS="unix:path=$folder/bus" "$@"
}

log_in() {
    systemd-run --quiet --unit=login --property=User="$person" --property=PAMName=login \
        --setenv=XDG_SESSION_TYPE=tty --setenv=XDG_SESSION_CLASS=user sleep infinity
    soon as_person systemctl --user show-environment
}

log_out() {
    systemctl stop login
}

is_gone() { ! systemctl is-active --quiet "user@$(id -u "$person")"; }

install() { apt-get install --yes "$1"; }

# Where a server answers, or nothing if it is off.
address() { as_person sayw list | sed -n "s|^$1 .*http://||p"; }
page() { curl --silent --fail --max-time 2 "http://$(address "$1")"; }
shows() { [ "$(page "$1")" = "$2" ]; }
site_works() { shows my-site "My site"; }
app_works() { [ "${APPS:-}" != yes ] || shows my-app "My app"; }
# The app notes each start in a file.
app_has_started() {
    local starts
    [ "${APPS:-}" = yes ] || return 0
    starts=$(as_person podman exec sayw-my-app busybox grep -c started /data/starts)
    if [ "$starts" != "$1" ]; then
        echo "The app remembers $starts starts, but it had $1" >&2
        return 1
    fi
}

process() { as_person systemctl --user show --property=MainPID --value "sayw-$1.service"; }
# The kernel adds " (deleted)" if the program was replaced since.
is_up_to_date() { [ "$(readlink "/proc/$(process "$1")/exe")" = /usr/bin/sayw ]; }
# Whether everything that was on has been looked after.
is_resumed() {
    [ "$(as_person systemctl --user show --property=SubState --value sayw.service)" = exited ]
}

# Everything that belongs to the person, apart from what servers say when they fail.
belongings() {
    find "$site" "/home/$person/.local/state/sayw" -type f ! -name '*.log' -exec sha256sum {} + | sort
}

# An app in an image that is made here, not downloaded.
make_app() {
    local files
    files=$(mktemp -d)
    mkdir "$files/bin" "$files/www"
    cp /usr/bin/busybox "$files/bin/"
    ln -s busybox "$files/bin/sh"
    ln -s busybox "$files/bin/httpd"
    echo "My app" > "$files/www/index.html"
    tar --directory="$files" --create . | as_person podman import \
        --change 'CMD ["/bin/sh", "-c", "echo started >> /data/starts; trap \"exit 0\" TERM; httpd -f -p 8080 -h /www & wait"]' \
        --change 'EXPOSE 8080/tcp' --change 'VOLUME /data' - localhost/my-app
}

before_restart() {
    step "Install it for someone who has never used it"
    apt-get update --quiet
    useradd --create-home --shell /bin/bash "$person"
    log_in
    install "$package"
    as_person sayw --version
    as_person systemctl --user is-enabled sayw.service
    never as_person systemctl --user is-active sayw.service
    as_person sayw scan
    as_person sayw always-on

    step "Run a website"
    as_person mkdir "$site"
    as_person tee "$site/index.html" <<< "My site"
    as_person sayw run my-site "$site" --ram 128MB
    site_works
    if [ "${APPS:-}" = yes ]; then
        step "Run an app"
        make_app
        as_person sayw run my-app --app localhost/my-app --ram 128MB
        app_works
    fi

    step "Log out, and log in again"
    log_out
    soon is_gone
    log_in
    soon site_works
    soon app_works
    app_has_started 2

    step "Upgrade while servers run"
    local app_before
    app_before=$(process my-app)
    is_up_to_date my-site
    install "$newer"
    soon is_up_to_date my-site
    soon site_works
    soon is_resumed
    # It could lose files that it has saved outside of the folders that it keeps.
    app_works
    [ "$(process my-app)" = "$app_before" ]

    step "Stay on when nobody is logged in"
    as_person sayw always-on on
    log_out
    # systemd waits for 10 seconds, in case someone comes back.
    sleep 15
    site_works
    app_works
}

after_restart() {
    step "Nobody has logged in since the restart"
    never systemctl is-active login
    soon site_works
    soon app_works
    app_has_started 3

    step "Don't stay on any more"
    log_in
    as_person sayw always-on off
    log_out
    soon is_gone

    step "Remove it"
    log_in
    soon site_works
    soon app_works
    local before
    before=$(belongings)
    echo "$before"
    apt-get remove --yes sayw
    never pgrep --uid "$person" --full sayw
    never test -e /usr/bin/sayw
    [ "$(belongings)" = "$before" ]

    step "Install it again"
    install "$newer"
    soon site_works
    soon app_works
    app_has_started 5

    step "Remove it with all of its settings for the whole computer"
    apt-get purge --yes sayw
    [ "$(belongings)" = "$before" ]
    [ "${APPS:-}" != yes ] || as_person podman volume exists sayw.files-my-app.1
    local left
    left=$(find /etc /usr /var -name '*sayw*' ! -path '/usr/src/*')
    [ -z "$left" ] || { echo "It left something behind: $left" >&2; exit 1; }
    log_out
}

case "$part" in
before-restart) before_restart ;;
after-restart) after_restart ;;
esac
printf '\nEverything worked.\n'
