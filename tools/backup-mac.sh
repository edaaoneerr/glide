#!/bin/sh
# Backup of glide's Mac settings (deletes and changes nothing).
# Usage: sh tools/backup-mac.sh
set -e
dst="$HOME/glide-backup-$(date +%Y%m%d-%H%M%S)"
mkdir -p "$dst"
src="$HOME/Library/Application Support/glide"
[ -d "$src" ] && cp -R "$src" "$dst/" && echo "copied: $src"
[ -d /Applications/glide.app ] && ditto /Applications/glide.app "$dst/glide.app" && echo "copied: /Applications/glide.app"
echo "backup: $dst"
