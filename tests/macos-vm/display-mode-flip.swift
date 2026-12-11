import Cocoa
// Switches the main display to another mode and back: what macOS does to windows on wake / screen plug.
let d = CGMainDisplayID()
let cur = CGDisplayCopyDisplayMode(d)!
let modes = (CGDisplayCopyAllDisplayModes(d, nil) as! [CGDisplayMode]).filter { $0.width != cur.width }
guard let other = modes.first else { print("no other mode"); exit(1) }
func set(_ m: CGDisplayMode) { var c: CGDisplayConfigRef?; CGBeginDisplayConfiguration(&c); CGConfigureDisplayWithDisplayMode(c, d, m, nil); CGCompleteDisplayConfiguration(c, .forSession) }
print("mode \(cur.width)x\(cur.height) -> \(other.width)x\(other.height) -> back")
set(other); Thread.sleep(forTimeInterval: 2); set(cur); Thread.sleep(forTimeInterval: 2)
