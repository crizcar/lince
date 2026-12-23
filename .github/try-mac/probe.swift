// Throwaway probe: what may a plain, ad-hoc signed binary do on the runner?
import AppKit
import ApplicationServices
import Carbon

setvbuf(stdout, nil, _IONBF, 0)
print("AXIsProcessTrusted", AXIsProcessTrusted())
print("CGPreflightPostEventAccess", CGPreflightPostEventAccess())
print("CGPreflightListenEventAccess", CGPreflightListenEventAccess())
print("CGPreflightScreenCaptureAccess", CGPreflightScreenCaptureAccess())
print("screens", NSScreen.screens.map { "\($0.frame) x\($0.backingScaleFactor)" })
print("secure input", IsSecureEventInputEnabled())

final class Panel: NSPanel {
    override var canBecomeKey: Bool { true }
}
final class V: NSView {
    override var acceptsFirstResponder: Bool { true }
    override func keyDown(with e: NSEvent) {
        print("KEY", e.keyCode, e.characters ?? "", "front:", front())
    }
}
func front() -> String { NSWorkspace.shared.frontmostApplication?.localizedName ?? "none" }

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let panel = Panel(contentRect: NSRect(x: 200, y: 400, width: 680, height: 200),
                  styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
panel.level = .popUpMenu
let fx = NSVisualEffectView(frame: NSRect(x: 0, y: 0, width: 680, height: 200))
fx.material = .popover; fx.state = .active; fx.blendingMode = .behindWindow
let v = V(frame: fx.bounds)
fx.addSubview(v)
panel.contentView = fx

var presses = 0
var spec = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
InstallEventHandler(GetEventDispatcherTarget(), { _, _, _ in
    presses += 1
    print("HOTKEY front before:", front())
    panel.makeKeyAndOrderFront(nil)
    panel.makeFirstResponder(v)
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) {
        print("shown key:", panel.isKeyWindow, "app active:", NSApp.isActive, "front after:", front())
    }
    return noErr
}, 1, &spec, nil, nil)
var ref: EventHotKeyRef?
let st = RegisterEventHotKey(UInt32(kVK_Space), UInt32(optionKey), EventHotKeyID(signature: 1, id: 1),
                             GetEventDispatcherTarget(), 0, &ref)
print("RegisterEventHotKey", st)

func run(_ path: String, _ args: [String]) {
    let p = Process(); p.executableURL = URL(fileURLWithPath: path); p.arguments = args
    p.terminationHandler = { print("ran", args.last ?? "", "->", $0.terminationStatus) }
    try? p.run()
}
func key(_ code: CGKeyCode, _ flags: CGEventFlags = []) {
    for down in [true, false] {
        let e = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down)!
        e.flags = flags
        e.post(tap: .cghidEventTap)
    }
}
func at(_ s: Double, _ f: @escaping () -> Void) { DispatchQueue.main.asyncAfter(deadline: .now() + s, execute: f) }
at(1) { print("post Option+Space with CGEvent"); key(49, .maskAlternate) }
at(3) { print("presses so far", presses); key(0) }
at(4) { run("/usr/sbin/screencapture", ["-x", "out/probe.png"]) }
at(6) { panel.orderOut(nil); print("hidden, front:", front()) }
at(7) { run("/usr/bin/osascript", ["-e", "tell application \"System Events\" to key code 49 using option down"]) }
at(12) {
    print("presses", presses)
    if let a = NSWorkspace.shared.frontmostApplication {
        let el = AXUIElementCreateApplication(a.processIdentifier)
        var w: CFTypeRef?
        let r = AXUIElementCopyAttributeValue(el, kAXFocusedWindowAttribute as CFString, &w)
        print("AX focused window of", front(), "->", r.rawValue)
    }
    exit(0)
}
app.run()
