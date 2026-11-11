#!/bin/bash
# Nautilus: right click > Scripts > Move with Ferry
[ $# -eq 0 ] && exit 0
exec ferry move "$@"
