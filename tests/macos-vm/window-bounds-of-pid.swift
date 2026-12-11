import Cocoa
let pid = Int(CommandLine.arguments[1])!
let l = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as! [[String:Any]]
var out: [String] = []
for d in l where (d[kCGWindowOwnerPID as String] as! Int) == pid {
  let b = d[kCGWindowBounds as String] as! [String:CGFloat]
  out.append("\(Int(b["X"]!)),\(Int(b["Y"]!)),\(Int(b["Width"]!)),\(Int(b["Height"]!))")
}
print(out.joined(separator: " "))
