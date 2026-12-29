#!/bin/sh
# Stand-in C compiler for the macos-check job only.
#
# `cargo check` never links, so the C code in ring, aws-lc and the
# bundled SQLite is never needed to prove that the Rust code type-checks
# for aarch64-apple-darwin. On a Linux runner there is no Mac compiler
# or SDK, so the job points CC/AR for that target at this script: it
# creates the empty output file the build script asked for and exits.
# The C code is not compiled at all; nothing here is used to build or
# release anything. A build script that probes the compiler for
# feature support would see the empty output, so this stays a
# type-and-cfg check only.
set -u

out=
prev=
for arg in "$@"; do
  if [ "$prev" = "-o" ]; then
    out=$arg
  fi
  case "$arg" in
    -Fo*) out=${arg#-Fo} ;;          # MSVC-style output file
    -o*) out=${arg#-o} ;;            # attached output file
  esac
  prev=$arg
done
# With no output file named (an `ar` call, a link probe) there is
# nothing to create; the build script only needs the call to succeed
# for a check, which never links.
[ -n "$out" ] && : > "$out"
exit 0
