#!/bin/sh
set -eu
mkdir -p /logs/verifier
if [ "$(cat /app/hello.txt 2>/dev/null)" = "Confuse Harbor" ]; then
  printf '1\n' > /logs/verifier/reward.txt
else
  printf '0\n' > /logs/verifier/reward.txt
fi
