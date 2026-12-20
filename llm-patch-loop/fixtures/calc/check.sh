#!/bin/sh
. ./lib.sh
fail=0
[ "$(add 2 3)" = "5" ] || { echo "lib.sh:2: add(2,3) expected 5 got $(add 2 3)"; fail=1; }
[ "$(mul 4 5)" = "20" ] || { echo "lib.sh:3: mul(4,5) expected 20 got $(mul 4 5)"; fail=1; }
exit $fail
