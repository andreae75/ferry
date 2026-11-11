#!/bin/bash
# Nautilus: right click > Scripts > Copy with Ferry
[ $# -eq 0 ] && exit 0
exec ferry copy "$@"
