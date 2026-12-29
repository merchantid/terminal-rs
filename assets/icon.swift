// Draws the app icon: `swift assets/icon.swift out.png`. The source of assets/icon.icns.
import AppKit

let size: CGFloat = 1024
let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 1024, pixelsHigh: 1024, bitsPerSample: 8, samplesPerPixel: 4,
                           hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
let g = NSGraphicsContext.current!.cgContext
func rgb(_ hex: UInt32, _ a: CGFloat = 1) -> CGColor {
    CGColor(red: CGFloat((hex >> 16) & 255) / 255, green: CGFloat((hex >> 8) & 255) / 255, blue: CGFloat(hex & 255) / 255, alpha: a)
}
let space = CGColorSpaceCreateDeviceRGB()

// macOS icon grid: an 824pt squircle centred on the 1024 canvas, with its own soft shadow.
let body = CGRect(x: 100, y: 100, width: 824, height: 824)
let shape = CGPath(roundedRect: body, cornerWidth: 186, cornerHeight: 186, transform: nil)
g.saveGState()
g.setShadow(offset: CGSize(width: 0, height: -12), blur: 28, color: rgb(0x000000, 0.35))
g.addPath(shape); g.setFillColor(rgb(0x101216)); g.fillPath()
g.restoreGState()

g.saveGState()
g.addPath(shape); g.clip()
let bg = CGGradient(colorsSpace: space, colors: [rgb(0x2a2e38), rgb(0x0c0d10)] as CFArray, locations: [0, 1])!
g.drawLinearGradient(bg, start: CGPoint(x: 512, y: 924), end: CGPoint(x: 512, y: 100), options: [])

// The sidebar: a darker strip with three group rows, the first one lit.
g.setFillColor(rgb(0x000000, 0.28)); g.fill(CGRect(x: 100, y: 100, width: 250, height: 824))
g.setFillColor(rgb(0xffffff, 0.07)); g.fill(CGRect(x: 350, y: 100, width: 4, height: 824))
for (i, y) in [716.0, 620.0, 524.0].enumerated() {
    let row = CGPath(roundedRect: CGRect(x: 152, y: y, width: 150, height: 56), cornerWidth: 28, cornerHeight: 28, transform: nil)
    g.addPath(row); g.setFillColor(i == 0 ? rgb(0x34d399) : rgb(0xffffff, 0.16)); g.fillPath()
}

// The prompt: a green chevron and a white cursor bar.
g.setLineCap(.round); g.setLineJoin(.round); g.setLineWidth(64)
g.setStrokeColor(rgb(0x34d399))
g.move(to: CGPoint(x: 450, y: 640)); g.addLine(to: CGPoint(x: 590, y: 512)); g.addLine(to: CGPoint(x: 450, y: 384)); g.strokePath()
g.setStrokeColor(rgb(0xf4f5f7))
g.move(to: CGPoint(x: 650, y: 384)); g.addLine(to: CGPoint(x: 800, y: 384)); g.strokePath()
g.restoreGState()

// A hairline rim so the dark body still has an edge on a dark Dock.
g.addPath(CGPath(roundedRect: body.insetBy(dx: 3, dy: 3), cornerWidth: 183, cornerHeight: 183, transform: nil))
g.setStrokeColor(rgb(0xffffff, 0.10)); g.setLineWidth(6); g.strokePath()

try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
