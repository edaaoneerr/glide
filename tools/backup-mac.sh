#!/bin/sh
# Backup of monkvm's Mac settings (deletes and changes nothing).
# Usage: sh tools/backup-mac.sh
set -e
dst="$HOME/monkvm-backup-$(date +%Y%m%d-%H%M%S)"
mkdir -p "$dst"
src="$HOME/Library/Application Support/monkvm"
[ -d "$src" ] && cp -R "$src" "$dst/" && echo "copied: $src"
[ -d /Applications/monkvm.app ] && ditto /Applications/monkvm.app "$dst/monkvm.app" && echo "copied: /Applications/monkvm.app"
echo "backup: $dst"
