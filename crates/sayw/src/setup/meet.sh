#!/bin/sh
# Pairs the board with the device that sets it up. Both introduce themselves over the
# connection that has started this.
export LC_ALL=C
XDG_RUNTIME_DIR=/run/user/$(id -u)
DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus
export XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS

# What runs the servers may have been started only now.
tries=0
until systemctl --user show-environment >/dev/null 2>&1; do
    tries=$((tries + 1))
    if [ "$tries" = 150 ]; then
        echo "nothing on the board runs the services of $(id -un)" >&2
        exit 1
    fi
    sleep 0.2
done
exec sayw internal-meet
