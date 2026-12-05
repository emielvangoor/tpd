#!/bin/sh
# User tpd's Nix packages (`nix profile add …`) live in the image's /nix; the profile's
# generations (~/.local/state/nix/profiles) and the list of packages live on the home disk. Every
# boot saves the list; when the image is new (its /nix lacks the store paths the generations point
# to, e.g. after `tpd-linux create`), the dangling generations go and the packages are installed
# again from the list.
set -eu

saved="$HOME/.local/state/tpd/profile.json"
if [ -e "$HOME/.nix-profile/manifest.json" ]; then
    mkdir -p "$(dirname "$saved")"
    nix profile list --json >"$saved.new"
    mv "$saved.new" "$saved"
elif [ -f "$saved" ]; then
    echo "tpd-linux: installing user tpd's Nix packages again (new image)"
    rm -f "$HOME/.nix-profile" "$HOME"/.local/state/nix/profiles/profile "$HOME"/.local/state/nix/profiles/profile-*-link
    jq -r '.elements[] | .originalUrl + "#" + .attrPath' "$saved" | while read -r installable; do
        nix profile add "$installable"
    done
    echo "tpd-linux: user tpd's Nix packages installed"
fi
