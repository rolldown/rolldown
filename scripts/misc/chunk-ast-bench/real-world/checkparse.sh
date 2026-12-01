#!/bin/bash
# checkparse.sh DIR: count JS files that fail `node --check` (as ESM)
bad=0; n=0; T=$(mktemp -d)
for f in $(find "$1" -name '*.js'); do n=$((n+1)); cp "$f" $T/x.mjs; node --check $T/x.mjs 2>/dev/null || { bad=$((bad+1)); echo "BAD $f"; }; done
echo "$1: $bad / $n fail"
