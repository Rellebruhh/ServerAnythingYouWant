#!/bin/sh
# Installs a package if there is one, and lets this person's servers run while nobody is
# signed in.
set -eu
export LC_ALL=C DEBIAN_FRONTEND=noninteractive
# Otherwise it could restart what this connection goes through.
export NEEDRESTART_SUSPEND=yes
person=$1 package=$2

# Waits while something else is installing, such as the system's own updates.
patiently() {
    tries=0
    until said=$("$@" 2>&1); do
        tries=$((tries + 1))
        case $said in
        *"lock /var/"* | *"lock was locked"* | *"Unable to lock"*) [ "$tries" -lt 60 ] ;;
        *) false ;;
        esac || {
            printf '%s\n' "$said" >&2
            return 1
        }
        sleep 5
    done
}

if [ -n "$package" ]; then
    # Many boards forget the time when they are off, and learn it from the network. Until
    # then, Debian refuses its own packages.
    tries=0
    until [ "$(timedatectl show --property=NTPSynchronized --value)" = yes ] || [ "$tries" = 60 ]; do
        tries=$((tries + 1))
        sleep 1
    done
    # An earlier attempt may have been cut off.
    patiently dpkg --configure --pending
    patiently apt-get --quiet update
    patiently apt-get --quiet --yes --no-remove install "$package"
fi
loginctl enable-linger "$person"
