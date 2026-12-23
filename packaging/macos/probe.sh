#!/bin/bash
# What Gatekeeper does with an ad-hoc signed app: from curl and from a browser.
set -x
sw_vers; uname -m; spctl --status
sudo spctl --global-enable || sudo spctl --master-enable; spctl --status
W=$(mktemp -d); OUT=$PWD; cd "$W"
A=Probe.app/Contents; mkdir -p $A/MacOS
cat > p.c <<'C'
#include <stdio.h>
#include <unistd.h>
#include <stdlib.h>
int main(int c,char**v){char p[512];snprintf(p,512,"%s/ran-%s",getenv("HOME"),"probe");FILE*f=fopen(p,"w");fprintf(f,"%s\n",v[0]);fclose(f);sleep(20);return 0;}
C
clang -arch arm64 -arch x86_64 -mmacosx-version-min=13.0 p.c -o $A/MacOS/probe
cat > $A/Info.plist <<'P'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>io.github.crizcar.probe</string>
<key>CFBundleExecutable</key><string>probe</string>
<key>CFBundleName</key><string>Probe</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>LSUIElement</key><true/>
</dict></plist>
P
codesign --force -s - Probe.app; codesign -dvvv Probe.app; codesign --verify --strict Probe.app; echo "verify $?"
tar czf p.tar.gz Probe.app
mkdir d; cp -R Probe.app d/; hdiutil create -quiet -volname Probe -srcfolder d -format UDZO p.dmg
python3 -m http.server 8123 >/dev/null 2>&1 & S=$!; sleep 2
try() { # name app
  rm -f ~/ran-probe
  echo "=== $1"; xattr -lr "$2"
  spctl -a -vv -t exec "$2"
  open "$2"; echo "open exit $?"; sleep 8
  if [ -f ~/ran-probe ]; then echo "RESULT $1: RAN from $(cat ~/ran-probe)"; else echo "RESULT $1: BLOCKED"; fi
  screencapture -x "$OUT/$1.png"
  pkill -x probe; pkill -x CoreServicesUIAgent; sleep 2
}
mkdir c1; curl -fsSL http://localhost:8123/p.tar.gz | tar xz -C c1; mkdir -p ~/Applications
cp -R c1/Probe.app ~/Applications/; try curl-tar ~/Applications/Probe.app; rm -rf ~/Applications/Probe.app
curl -fsSLO --output-dir c1 http://localhost:8123/p.dmg; xattr -l c1/p.dmg
Q="0083;$(printf %x $(date +%s));Safari;$(uuidgen)"
cp p.dmg q.dmg; xattr -w com.apple.quarantine "$Q" q.dmg; xattr -l q.dmg
spctl -a -vv -t open --context context:primary-signature q.dmg
hdiutil attach -nobrowse q.dmg; ls /Volumes; mount | grep Probe
try dmg-mounted /Volumes/Probe/Probe.app
ditto /Volumes/Probe/Probe.app /Applications/Probe.app; try dmg-copied /Applications/Probe.app
xattr -w com.apple.quarantine "$Q" /Applications/Probe.app; try app-quarantined /Applications/Probe.app
xattr -dr com.apple.quarantine /Applications/Probe.app; try quarantine-removed /Applications/Probe.app
hdiutil detach /Volumes/Probe
echo "=== apps layout"
ls -laO /Applications /Applications/Utilities /System/Library/CoreServices/Finder.app | head -80
ls /System/Applications /System/Applications/Utilities
kill $S; exit 0
