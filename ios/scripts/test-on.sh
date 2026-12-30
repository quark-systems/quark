#!/bin/bash
# Runs the app's tests on one simulator, for .github/workflows/ios.yml, which built them.
#   ios/scripts/test-on.sh "iPhone 17" [QuarkTests|QuarkUITests]
# With no second word it runs every test; with one, only that test bundle.
set -uo pipefail
device="$1"
filter=""
[ $# -ge 2 ] && filter="-only-testing:$2"
out="$RUNNER_TEMP/$device"
mkdir -p "$out"

id="$(xcrun simctl list devices available -j | jq -r --arg n "$device" '[.devices | to_entries[] | select(.key | contains("iOS-26")) | .value[] | select(.name | startswith($n))] | last | .udid // empty')"
[ -n "$id" ] || { echo "::error::no $device simulator with iOS 26"; exit 1; }
# A simulator's first start takes minutes on a runner: not on the tests' time.
xcrun simctl bootstatus "$id" -b > /dev/null

# A fresh one for each device: the tests answer its decisions.
node ios/scripts/stub.mjs & stub=$!
xcodebuild test-without-building -project ios/Quark.xcodeproj -scheme Quark -destination "id=$id" \
  -derivedDataPath "$RUNNER_TEMP/dd" -resultBundlePath "$out/test.xcresult" -parallel-testing-enabled NO \
  $filter \
  > "$out/test.log" 2>&1
status=$?
kill "$stub"
wait "$stub" 2> /dev/null

grep -E "Test Case|\*\* TEST" "$out/test.log" || tail -60 "$out/test.log"
grep -A 150 "error:" "$out/test.log" | head -400
xcrun xcresulttool export attachments --path "$out/test.xcresult" --output-path "$RUNNER_TEMP/shots/$device"
# The next one needs the memory.
xcrun simctl shutdown "$id"
exit "$status"
