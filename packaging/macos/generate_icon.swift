import AppKit
import Foundation

let args = CommandLine.arguments
guard args.count >= 2 else {
    fputs("Usage: generate_icon.swift <output.png>\n", stderr)
    exit(2)
}
let outPath = args[1]
let size: CGFloat = 1024

let img = NSImage(size: NSSize(width: size, height: size))
img.lockFocus()

let rect = NSRect(x: 64, y: 64, width: size - 128, height: size - 128)
let bgPath = NSBezierPath(roundedRect: rect, xRadius: 210, yRadius: 210)
let gradient = NSGradient(colors: [
    NSColor(calibratedRed: 0.06, green: 0.25, blue: 0.19, alpha: 1.0),
    NSColor(calibratedRed: 0.12, green: 0.56, blue: 0.39, alpha: 1.0),
])!
gradient.draw(in: bgPath, angle: -45)

// Crisp subtle inner highlight
NSColor(calibratedWhite: 1.0, alpha: 0.18).setStroke()
bgPath.lineWidth = 10
bgPath.stroke()

// Bold white monogram
let attrs: [NSAttributedString.Key: Any] = [
    .font: NSFont.systemFont(ofSize: 330, weight: .heavy),
    .foregroundColor: NSColor.white,
]
let title = "Czz" as NSString
let tSize = title.size(withAttributes: attrs)
let drawPoint = NSPoint(x: (size - tSize.width) / 2, y: (size - tSize.height) / 2 + 24)
title.draw(at: drawPoint, withAttributes: attrs)

// Accent bar under monogram
let barRect = NSRect(x: (size - 320) / 2, y: 255, width: 320, height: 26)
let bar = NSBezierPath(roundedRect: barRect, xRadius: 13, yRadius: 13)
NSColor(calibratedRed: 0.58, green: 0.90, blue: 0.69, alpha: 1.0).setFill()
bar.fill()

img.unlockFocus()

guard let tiff = img.tiffRepresentation,
      let rep = NSBitmapImageRep(data: tiff),
      let png = rep.representation(using: .png, properties: [:]) else {
    fputs("Failed to encode PNG icon\n", stderr)
    exit(1)
}
try png.write(to: URL(fileURLWithPath: outPath))
