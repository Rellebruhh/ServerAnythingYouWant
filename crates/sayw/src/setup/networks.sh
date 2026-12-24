#!/bin/sh
# Lists the wireless networks nearby.
set -eu
# Names can have any letters, but the rest should be in English.
export LC_ALL=C.UTF-8
nmcli radio wifi on
nmcli --terse --escape yes --fields SIGNAL,SECURITY,SSID device wifi list --rescan yes
