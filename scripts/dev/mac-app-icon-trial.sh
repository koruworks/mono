#!/bin/bash
# SPDX-License-Identifier: MPL-2.0
#
# Can a Koru app have a Dock icon of its own on a Mac?
#
# The Dock shows one icon for each application, not for each window. The
# proposal (docs/features/koru-apps/ROADMAP.md) is a small .app for each app,
# which starts Koru's program. This tries three ways to do that. It uses a tiny
# stand-in for Koru, because the real one draws its own logo on the Dock icon
# when it starts, which would hide the answer.
#
#   A red     the small app starts the program inside the stand-in's own .app
#   B green   the small app holds its own copy of the program
#   C purple  the small app holds a link to the program
#
# Everything is in ~/Applications/KoruIconTrial. Koru is not started or changed.
#
#   ./scripts/dev/mac-app-icon-trial.sh          build the three, open them, report
#   ./scripts/dev/mac-app-icon-trial.sh report   print the report again
#   ./scripts/dev/mac-app-icon-trial.sh clean    close them and delete the folder

set -u

TRIAL="$HOME/Applications/KoruIconTrial"
WORK="$TRIAL/work"
HOST="$TRIAL/Stand-in Koru.app"
HOST_PROGRAM="$HOST/Contents/MacOS/standin"

fail() { echo "[trial] $*" >&2; exit 1; }

[ "$(uname -s)" = "Darwin" ] || fail "this runs on a Mac only."

quit_all() { pkill -f "$TRIAL/" 2>/dev/null; sleep 1; }

name_of() {
    case "$1" in
        A) echo "Trial A Red" ;;
        B) echo "Trial B Green" ;;
        C) echo "Trial C Purple" ;;
    esac
}

report() {
    echo
    echo "macOS $(sw_vers -productVersion), $(uname -m)"
    for letter in A B C; do
        echo
        echo "== $(name_of "$letter")"
        cat "$WORK/$letter.build" 2>/dev/null
        if [ ! -f "$WORK/$letter.report" ]; then
            echo "RESULT: it did not open"
            continue
        fi
        cat "$WORK/$letter.report"
        lower=$(echo "$letter" | tr 'ABC' 'abc')
        if grep -qx "macOS says it is: do.koru.trial.$lower" "$WORK/$letter.report"; then
            echo "RESULT: macOS sees it as an app of its own"
        else
            echo "RESULT: macOS does NOT see it as an app of its own"
        fi
    done
    cat <<'TEXT'

Now look at the Dock and try each of the three:
  1. Is there a red A, a green B and a purple C? A blue K means that one failed.
  2. Right-click it: Options > Keep in Dock. Quit it, then click it in the Dock.
     Does it open again, as one icon and not two?
  3. Did macOS show any warning when it opened?
  4. Press "Ask for the microphone". Which name does macOS show?

Send back everything printed above, and your answers for A, B and C.
When done: ./scripts/dev/mac-app-icon-trial.sh clean
TEXT
}

case "${1:-run}" in
    run) ;;
    report) report; exit 0 ;;
    clean)
        quit_all
        rm -rf "$HOME/Applications/KoruIconTrial"
        echo "[trial] closed and deleted. Remove any icon you kept in the Dock by dragging it out."
        exit 0
        ;;
    *) fail "unknown command '$1' (run, report or clean)." ;;
esac

xcrun --find clang >/dev/null 2>&1 || fail "clang was not found. Run: xcode-select --install"

quit_all
rm -rf "$HOME/Applications/KoruIconTrial"
mkdir -p "$WORK" || fail "could not make $WORK."

# The stand-in for Koru: an ordinary program with a window. It says who macOS
# thinks it is. It also draws the icons, so no picture is needed.
cat > "$WORK/standin.m" <<'CODE'
#import <AVFoundation/AVFoundation.h>
#import <Cocoa/Cocoa.h>

@interface Trial : NSObject <NSApplicationDelegate>
@property(strong) NSWindow *window;
@property(strong) NSTextField *text;
@property(copy) NSString *letter;
@property(copy) NSString *reportPath;
@end

@implementation Trial
- (void)applicationDidFinishLaunching:(NSNotification *)note {
    self.window = [[NSWindow alloc]
        initWithContentRect:NSMakeRect(0, 0, 620, 220)
                  styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable
                    backing:NSBackingStoreBuffered
                      defer:NO];
    self.window.releasedWhenClosed = NO;
    self.window.title = [NSString stringWithFormat:@"Koru icon trial %@", self.letter];
    self.text = [NSTextField wrappingLabelWithString:@"..."];
    self.text.frame = NSMakeRect(20, 70, 580, 130);
    [self.window.contentView addSubview:self.text];
    NSButton *button = [NSButton buttonWithTitle:@"Ask for the microphone"
                                          target:self
                                          action:@selector(askMicrophone:)];
    button.frame = NSMakeRect(20, 20, 220, 32);
    [self.window.contentView addSubview:button];
    [self.window center];
    CGFloat step = [self.letter isEqualToString:@"A"] ? 240 : [self.letter isEqualToString:@"B"] ? 0 : -240;
    NSPoint origin = self.window.frame.origin;
    [self.window setFrameOrigin:NSMakePoint(origin.x, origin.y + step)];
    [self.window makeKeyAndOrderFront:nil];
    [self performSelector:@selector(writeReport) withObject:nil afterDelay:1.0];
}

- (void)writeReport {
    NSRunningApplication *me = [NSRunningApplication currentApplication];
    NSString *report = [NSString
        stringWithFormat:@"macOS says it is: %@\nname: %@\napp: %@\nthe program says it is: %@\nprogram: %@\n",
                         me.bundleIdentifier, me.localizedName, me.bundleURL.path,
                         [NSBundle mainBundle].bundleIdentifier, me.executableURL.path];
    self.text.stringValue = report;
    [report writeToFile:self.reportPath atomically:YES encoding:NSUTF8StringEncoding error:nil];
}

- (void)askMicrophone:(id)sender {
    [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio
                             completionHandler:^(BOOL granted) {
                               dispatch_async(dispatch_get_main_queue(), ^{
                                 self.text.stringValue = [self.text.stringValue
                                     stringByAppendingFormat:@"microphone: %@\n", granted ? @"allowed" : @"refused"];
                               });
                             }];
}

- (BOOL)applicationShouldTerminateAfterLastWindowClosed:(NSApplication *)app {
    return YES;
}
@end

static int drawIcon(NSString *letter, CGFloat r, CGFloat g, CGFloat b, NSString *path) {
    NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL
                                                                    pixelsWide:1024
                                                                    pixelsHigh:1024
                                                                 bitsPerSample:8
                                                               samplesPerPixel:4
                                                                      hasAlpha:YES
                                                                      isPlanar:NO
                                                                colorSpaceName:NSCalibratedRGBColorSpace
                                                                   bytesPerRow:0
                                                                  bitsPerPixel:0];
    [NSGraphicsContext saveGraphicsState];
    [NSGraphicsContext setCurrentContext:[NSGraphicsContext graphicsContextWithBitmapImageRep:rep]];
    [[NSColor colorWithCalibratedRed:r green:g blue:b alpha:1] setFill];
    [[NSBezierPath bezierPathWithRoundedRect:NSMakeRect(100, 100, 824, 824) xRadius:185 yRadius:185] fill];
    NSDictionary *style = @{
        NSFontAttributeName : [NSFont boldSystemFontOfSize:560],
        NSForegroundColorAttributeName : [NSColor whiteColor]
    };
    NSSize size = [letter sizeWithAttributes:style];
    [letter drawAtPoint:NSMakePoint((1024 - size.width) / 2, (1024 - size.height) / 2) withAttributes:style];
    [NSGraphicsContext restoreGraphicsState];
    NSData *png = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
    return [png writeToFile:path atomically:YES] ? 0 : 1;
}

int main(int argc, const char *argv[]) {
    @autoreleasepool {
        if (argc == 7 && strcmp(argv[1], "--icon") == 0) {
            return drawIcon(@(argv[2]), atof(argv[3]), atof(argv[4]), atof(argv[5]), @(argv[6]));
        }
        static Trial *trial;
        trial = [Trial new];
        trial.letter = argc > 1 ? @(argv[1]) : @"K";
        trial.reportPath = argc > 2 ? @(argv[2]) : @"/dev/null";
        NSApplication *app = [NSApplication sharedApplication];
        [app setActivationPolicy:NSApplicationActivationPolicyRegular];
        app.delegate = trial;
        [app activateIgnoringOtherApps:YES];
        [app run];
    }
    return 0;
}
CODE

xcrun clang -fobjc-arc -Wno-deprecated-declarations -framework Cocoa -framework AVFoundation \
    -o "$WORK/standin" "$WORK/standin.m" || fail "the stand-in did not compile."

# plist <file> <id> <name> <program>
plist() {
    cat > "$1" <<XML
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key><string>$2</string>
    <key>CFBundleName</key><string>$3</string>
    <key>CFBundleDisplayName</key><string>$3</string>
    <key>CFBundleExecutable</key><string>$4</string>
    <key>CFBundleIconFile</key><string>icon</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>1.0</string>
    <key>CFBundleVersion</key><string>1</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSMicrophoneUsageDescription</key><string>This only tests which name macOS shows. Nothing is recorded.</string>
</dict>
</plist>
XML
}

# icon <letter> <red> <green> <blue> <file.icns>
icon() {
    set_dir="$WORK/$1.iconset"
    mkdir -p "$set_dir"
    "$WORK/standin" --icon "$1" "$2" "$3" "$4" "$WORK/$1.png" || fail "could not draw the icon $1."
    for size in 16 32 128 256 512; do
        double=$((size * 2))
        sips -z "$size" "$size" "$WORK/$1.png" --out "$set_dir/icon_${size}x${size}.png" >/dev/null \
            || fail "sips could not size the icon $1."
        sips -z "$double" "$double" "$WORK/$1.png" --out "$set_dir/icon_${size}x${size}@2x.png" >/dev/null \
            || fail "sips could not size the icon $1."
    done
    iconutil -c icns "$set_dir" -o "$5" || fail "iconutil could not make the icon $1."
}

# "Koru.app", with a blue K.
mkdir -p "$HOST/Contents/MacOS" "$HOST/Contents/Resources"
cp "$WORK/standin" "$HOST_PROGRAM"
plist "$HOST/Contents/Info.plist" do.koru.trial.host "Stand-in Koru" standin
icon K 0.15 0.40 0.95 "$HOST/Contents/Resources/icon.icns"
codesign --force --sign - "$HOST" 2>"$WORK/host.sign" || fail "the stand-in could not be signed: $(cat "$WORK/host.sign")"

# small_app <letter> <red> <green> <blue>
small_app() {
    letter=$1
    lower=$(echo "$letter" | tr 'ABC' 'abc')
    app="$TRIAL/$(name_of "$letter").app"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    plist "$app/Contents/Info.plist" "do.koru.trial.$lower" "$(name_of "$letter")" launcher
    icon "$letter" "$2" "$3" "$4" "$app/Contents/Resources/icon.icns"

    case "$letter" in
        A) program="$HOST_PROGRAM" ;;
        # -c: a copy that shares its bytes with the first, so it costs no room.
        B) program="$app/Contents/MacOS/program"
           cp -c "$HOST_PROGRAM" "$program" 2>/dev/null || cp "$HOST_PROGRAM" "$program" ;;
        C) program="$app/Contents/MacOS/program"
           ln -s "$HOST_PROGRAM" "$program" ;;
    esac

    # The launcher becomes the program: same process, so one Dock icon.
    cat > "$WORK/$letter.c" <<CODE
#include <stdio.h>
#include <unistd.h>
int main(void) {
    char *const arguments[] = {"$program", "$letter", "$WORK/$letter.report", NULL};
    execv(arguments[0], arguments);
    perror("execv");
    return 1;
}
CODE
    xcrun clang -o "$app/Contents/MacOS/launcher" "$WORK/$letter.c" || fail "the launcher $letter did not compile."

    # Signed on this machine, as Koru would have to. A failure is a result too.
    {
        [ "$letter" = B ] && codesign --force --sign - "$program" 2>&1
        if codesign --force --sign - "$app" 2>&1; then echo "signing: ok"; else echo "signing: FAILED"; fi
        if codesign --verify --strict "$app" 2>&1; then echo "signature check: ok"; else echo "signature check: FAILED"; fi
    } > "$WORK/$letter.build"
}

small_app A 0.85 0.15 0.15
small_app B 0.10 0.60 0.25
small_app C 0.50 0.20 0.75

for letter in A B C; do
    echo "[trial] opening $(name_of "$letter")..."
    open "$TRIAL/$(name_of "$letter").app" 2>>"$WORK/$letter.build" \
        || echo "opening: FAILED" >> "$WORK/$letter.build"
done

# Up to 20 seconds, in case macOS asks something first.
waited=0
while [ "$waited" -lt 20 ]; do
    [ -f "$WORK/A.report" ] && [ -f "$WORK/B.report" ] && [ -f "$WORK/C.report" ] && break
    sleep 1
    waited=$((waited + 1))
done
report
