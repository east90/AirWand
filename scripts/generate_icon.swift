import Foundation
import CoreGraphics
import ImageIO
import AppKit

let size: CGFloat = 1024
let colorSpace = CGColorSpaceCreateDeviceRGB()
guard let ctx = CGContext(
    data: nil,
    width: Int(size),
    height: Int(size),
    bitsPerComponent: 8,
    bytesPerRow: 0,
    space: colorSpace,
    bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
) else {
    fatalError("Failed to create CGContext")
}

ctx.setAllowsAntialiasing(true)
ctx.setShouldAntialias(true)
ctx.interpolationQuality = .high

func color(_ r: CGFloat, _ g: CGFloat, _ b: CGFloat, _ a: CGFloat = 1.0) -> CGColor {
    CGColor(colorSpace: colorSpace, components: [r/255.0, g/255.0, b/255.0, a])!
}

// Apple HIG macOS squircle inset (~100px margin on 1024x1024)
let iconRect = CGRect(x: 100, y: 100, width: 824, height: 824)
let squircleRadius: CGFloat = 185
let squirclePath = CGPath(roundedRect: iconRect, cornerWidth: squircleRadius, cornerHeight: squircleRadius, transform: nil)

// 1. Subtle macOS outer drop shadow
ctx.saveGState()
ctx.setShadow(offset: CGSize(width: 0, height: -18), blur: 36, color: color(0, 0, 0, 0.34))
ctx.addPath(squirclePath)
ctx.setFillColor(color(20, 28, 44, 1.0))
ctx.fillPath()
ctx.restoreGState()

// 2. Clip to squircle & draw rich macOS titanium-indigo vertical gradient
ctx.saveGState()
ctx.addPath(squirclePath)
ctx.clip()

let bgColors = [
    color(48, 66, 98),   // top slate-indigo
    color(26, 36, 56),   // mid midnight
    color(16, 22, 36)    // bottom deep navy
] as CFArray
let bgGradient = CGGradient(colorsSpace: colorSpace, colors: bgColors, locations: [0.0, 0.55, 1.0])!
ctx.drawLinearGradient(
    bgGradient,
    start: CGPoint(x: 512, y: 924),
    end: CGPoint(x: 512, y: 100),
    options: []
)

// Subtle radial ambient glow behind the remote (soft Apple blue)
let glowColors = [
    color(56, 189, 248, 0.26),
    color(56, 189, 248, 0.08),
    color(56, 189, 248, 0.0)
] as CFArray
let glowGradient = CGGradient(colorsSpace: colorSpace, colors: glowColors, locations: [0.0, 0.45, 1.0])!
ctx.drawRadialGradient(
    glowGradient,
    startCenter: CGPoint(x: 545, y: 520),
    startRadius: 20,
    endCenter: CGPoint(x: 545, y: 520),
    endRadius: 390,
    options: []
)

// Top subtle glass rim highlight inside squircle
ctx.saveGState()
let innerRimRect = iconRect.insetBy(dx: 2, dy: 2)
let innerRimPath = CGPath(roundedRect: innerRimRect, cornerWidth: squircleRadius - 2, cornerHeight: squircleRadius - 2, transform: nil)
ctx.addPath(innerRimPath)
ctx.setStrokeColor(color(255, 255, 255, 0.16))
ctx.setLineWidth(4)
ctx.strokePath()
ctx.restoreGState()

// 3. Delicate concentric soundwave arcs radiating to the right of the remote
let waveCenter = CGPoint(x: 530, y: 525)
let waveRadii: [(CGFloat, CGFloat, CGFloat)] = [
    (155, 16, 0.85),
    (215, 14, 0.50),
    (275, 12, 0.24)
]
for (radius, width, alpha) in waveRadii {
    ctx.saveGState()
    ctx.setLineCap(.round)
    ctx.setLineWidth(width)
    ctx.setStrokeColor(color(56, 189, 248, alpha))
    ctx.addArc(
        center: waveCenter,
        radius: radius,
        startAngle: -CGFloat.pi * 0.24,
        endAngle: CGFloat.pi * 0.24,
        clockwise: false
    )
    ctx.strokePath()
    ctx.restoreGState()
}

// 4. Sleek minimalist Chromecast Remote (G9N9N) pill body (slightly left of center to balance waves)
let remoteW: CGFloat = 236
let remoteH: CGFloat = 576
let remoteRect = CGRect(x: 342, y: 224, width: remoteW, height: remoteH)
let remoteRadius: CGFloat = 118
let remotePath = CGPath(roundedRect: remoteRect, cornerWidth: remoteRadius, cornerHeight: remoteRadius, transform: nil)

// Remote drop shadow
ctx.saveGState()
ctx.setShadow(offset: CGSize(width: 0, height: -18), blur: 32, color: color(0, 0, 0, 0.45))
ctx.addPath(remotePath)
ctx.setFillColor(color(240, 244, 248))
ctx.fillPath()
ctx.restoreGState()

// Remote matte frosted-white / silver gradient fill
ctx.saveGState()
ctx.addPath(remotePath)
ctx.clip()
let bodyColors = [
    color(252, 253, 255),
    color(234, 239, 246),
    color(214, 222, 233)
] as CFArray
let bodyGradient = CGGradient(colorsSpace: colorSpace, colors: bodyColors, locations: [0.0, 0.6, 1.0])!
ctx.drawLinearGradient(
    bodyGradient,
    start: CGPoint(x: remoteRect.minX, y: remoteRect.maxY),
    end: CGPoint(x: remoteRect.maxX, y: remoteRect.minY),
    options: []
)

// Subtle rim highlight on remote body
ctx.addPath(CGPath(roundedRect: remoteRect.insetBy(dx: 2, dy: 2), cornerWidth: remoteRadius - 2, cornerHeight: remoteRadius - 2, transform: nil))
ctx.setStrokeColor(color(255, 255, 255, 0.75))
ctx.setLineWidth(4)
ctx.strokePath()
ctx.restoreGState()

// 5. Circular D-pad ring at top of remote
let dpadCenter = CGPoint(x: remoteRect.midX, y: remoteRect.maxY - 122)
let dpadOuterR: CGFloat = 82
let dpadInnerR: CGFloat = 34

// Recessed D-pad track
ctx.saveGState()
ctx.addArc(center: dpadCenter, radius: dpadOuterR, startAngle: 0, endAngle: .pi * 2, clockwise: false)
ctx.setFillColor(color(220, 227, 236))
ctx.fillPath()

ctx.addArc(center: dpadCenter, radius: dpadOuterR, startAngle: 0, endAngle: .pi * 2, clockwise: false)
ctx.setStrokeColor(color(192, 202, 216, 0.9))
ctx.setLineWidth(3)
ctx.strokePath()

// Center OK button with gentle lift
ctx.setShadow(offset: CGSize(width: 0, height: -3), blur: 6, color: color(0, 0, 0, 0.14))
ctx.addArc(center: dpadCenter, radius: dpadInnerR, startAngle: 0, endAngle: .pi * 2, clockwise: false)
ctx.setFillColor(color(250, 252, 255))
ctx.fillPath()
ctx.restoreGState()

// 6. Two rows of minimalist buttons below D-pad
let btnR: CGFloat = 28
let leftX = remoteRect.midX - 46
let rightX = remoteRect.midX + 46
let row1Y = remoteRect.maxY - 260
let row2Y = remoteRect.maxY - 342

// Row 1 Left (Back)
ctx.saveGState()
ctx.setShadow(offset: CGSize(width: 0, height: -2), blur: 4, color: color(0, 0, 0, 0.10))
ctx.addArc(center: CGPoint(x: leftX, y: row1Y), radius: btnR, startAngle: 0, endAngle: .pi * 2, clockwise: false)
ctx.setFillColor(color(218, 225, 235))
ctx.fillPath()
ctx.restoreGState()

// Row 1 Right (Voice Key — vibrant Apple Cyan/Blue highlight!)
ctx.saveGState()
ctx.setShadow(offset: CGSize(width: 0, height: 0), blur: 18, color: color(14, 165, 233, 0.55))
let voiceCenter = CGPoint(x: rightX, y: row1Y)
let voicePath = CGPath(ellipseIn: CGRect(x: voiceCenter.x - btnR, y: voiceCenter.y - btnR, width: btnR * 2, height: btnR * 2), transform: nil)
ctx.addPath(voicePath)
ctx.clip()
let voiceColors = [
    color(56, 189, 248),
    color(2, 132, 199)
] as CFArray
let voiceGrad = CGGradient(colorsSpace: colorSpace, colors: voiceColors, locations: [0.0, 1.0])!
ctx.drawLinearGradient(
    voiceGrad,
    start: CGPoint(x: voiceCenter.x, y: voiceCenter.y + btnR),
    end: CGPoint(x: voiceCenter.x, y: voiceCenter.y - btnR),
    options: []
)
ctx.restoreGState()

// Minimal crisp white mic glyph inside the Voice button
ctx.saveGState()
ctx.setFillColor(color(255, 255, 255, 0.96))
ctx.setStrokeColor(color(255, 255, 255, 0.96))
ctx.setLineCap(.round)
let micCapsule = CGRect(x: voiceCenter.x - 6, y: voiceCenter.y - 3, width: 12, height: 18)
ctx.addPath(CGPath(roundedRect: micCapsule, cornerWidth: 6, cornerHeight: 6, transform: nil))
ctx.fillPath()
ctx.setLineWidth(3.2)
ctx.addArc(center: CGPoint(x: voiceCenter.x, y: voiceCenter.y + 1), radius: 11, startAngle: .pi, endAngle: 0, clockwise: false)
ctx.strokePath()
ctx.move(to: CGPoint(x: voiceCenter.x, y: voiceCenter.y - 10))
ctx.addLine(to: CGPoint(x: voiceCenter.x, y: voiceCenter.y - 15))
ctx.strokePath()
ctx.restoreGState()

// Row 2 Left & Right (subtle minimal dots)
for bx in [leftX, rightX] {
    ctx.saveGState()
    ctx.addArc(center: CGPoint(x: bx, y: row2Y), radius: btnR, startAngle: 0, endAngle: .pi * 2, clockwise: false)
    ctx.setFillColor(color(218, 225, 235))
    ctx.fillPath()
    ctx.restoreGState()
}

// Bottom subtle status indicator LED pill (matching G9N9N lower body)
ctx.saveGState()
let ledRect = CGRect(x: remoteRect.midX - 18, y: remoteRect.minY + 62, width: 36, height: 8)
ctx.addPath(CGPath(roundedRect: ledRect, cornerWidth: 4, cornerHeight: 4, transform: nil))
ctx.setFillColor(color(186, 198, 214, 0.85))
ctx.fillPath()
ctx.restoreGState()

ctx.restoreGState() // end squircle clip

guard let image = ctx.makeImage() else {
    fatalError("Failed to make CGImage")
}

let outPath = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "config/AppIcon.png"
let url = URL(fileURLWithPath: outPath) as CFURL
guard let dest = CGImageDestinationCreateWithURL(url, "public.png" as CFString, 1, nil) else {
    fatalError("Failed to create image destination")
}
CGImageDestinationAddImage(dest, image, nil)
guard CGImageDestinationFinalize(dest) else {
    fatalError("Failed to write PNG")
}
print("Rendered icon -> \(outPath)")
