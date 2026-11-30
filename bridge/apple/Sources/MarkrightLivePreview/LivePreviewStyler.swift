import Foundation
import MarkrightCore

#if canImport(AppKit)
import AppKit
public typealias PlatformFont = NSFont
public typealias PlatformColor = NSColor
#elseif canImport(UIKit)
import UIKit
public typealias PlatformFont = UIFont
public typealias PlatformColor = UIColor
#endif

/// Display theme for live preview. All values are display attributes only.
@MainActor
public struct LivePreviewTheme {
    public var font: PlatformFont
    public var codeFont: PlatformFont
    public var textColor: PlatformColor
    public var secondaryColor: PlatformColor
    public var linkColor: PlatformColor
    public var codeBackground: PlatformColor
    /// Space reserved below a block for each image or include it shows
    /// (MRK-70). 0, the default, reserves none: the host shows no media.
    public var mediaBlockHeight: CGFloat = 0

    public init(size: CGFloat = 14) {
        font = .systemFont(ofSize: size)
        codeFont = .monospacedSystemFont(ofSize: size, weight: .regular)
        #if canImport(AppKit)
        textColor = .textColor
        secondaryColor = .secondaryLabelColor
        linkColor = .linkColor
        codeBackground = .quaternaryLabelColor
        #else
        textColor = .label
        secondaryColor = .secondaryLabel
        linkColor = .link
        codeBackground = .quaternarySystemFill
        #endif
    }

    /// Base attributes for every range before roles apply.
    public var baseAttributes: [NSAttributedString.Key: Any] {
        [.font: font, .foregroundColor: textColor]
    }
}

/// Marks a range as hidden syntax, so hosts and tests can tell display-only
/// hiding apart from real content. Value: true.
public extension NSAttributedString.Key {
    static let markrightHiddenSyntax = NSAttributedString.Key("MarkrightHiddenSyntax")
    static let markrightRole = NSAttributedString.Key("MarkrightRole")
}

/// Applies a `LivePreview` to attributed text. It changes attributes only;
/// characters are never inserted, removed or replaced.
@MainActor
public struct LivePreviewStyler {
    public var theme: LivePreviewTheme

    public init(theme: LivePreviewTheme = LivePreviewTheme()) {
        self.theme = theme
    }

    public func apply(_ preview: LivePreview, to text: NSMutableAttributedString) {
        let length = text.length
        let all = NSRange(location: 0, length: length)
        text.setAttributes(theme.baseAttributes, range: all)
        for decoration in ordered(preview.decorations) {
            let range = NSIntersectionRange(decoration.range, all)
            guard range.length > 0 || decoration.range.length == 0, NSMaxRange(decoration.range) <= length else {
                continue
            }
            style(decoration, range: range, in: text)
        }
    }

    /// Apply a session update (MRK-69): reset each range in `restyle` to
    /// the base style and apply the changed decorations clipped to it.
    /// Attributes outside the ranges are left as they are. The result
    /// equals `apply(preview, to:)` when the text's attributes were last
    /// set from the session's previous update.
    public func apply(_ preview: LivePreview, restyle: PreviewRestyle, to text: NSMutableAttributedString) {
        if restyle.isFull {
            apply(preview, to: text)
            return
        }
        let length = text.length
        let decorations = ordered(restyle.changed)
        for dirty in restyle.ranges {
            let range = NSIntersectionRange(dirty, NSRange(location: 0, length: length))
            guard range.length > 0 else { continue }
            text.setAttributes(theme.baseAttributes, range: range)
            for decoration in decorations where NSMaxRange(decoration.range) <= length {
                let clipped = NSIntersectionRange(decoration.range, range)
                if clipped.length > 0 { style(decoration, range: clipped, in: text) }
            }
        }
    }

    /// Block styles first, then inline styles, hidden syntax last so it
    /// wins over any style under it. Ties keep projection order, so a full
    /// and a range-restricted apply give the same attributes.
    private func ordered(_ decorations: [PreviewDecoration]) -> [PreviewDecoration] {
        decorations.enumerated()
            .sorted { (rank($0.element.role), $0.offset) < (rank($1.element.role), $1.offset) }
            .map(\.element)
    }

    private func rank(_ role: PreviewRole) -> Int {
        switch role {
        case .codeBlock, .table, .html, .directive, .heading: return 0
        case .syntax: return 2
        default: return 1
        }
    }

    /// The width of one monospaced column, for table pads.
    private var columnWidth: CGFloat {
        let space = NSAttributedString(string: " ", attributes: [.font: theme.codeFont])
        return space.size().width
    }

    /// The last line of `range` in `text`, without its line break. Media
    /// space goes under it only, so a block's other lines keep their
    /// spacing. It depends only on the decoration's whole range, so a
    /// clipped apply gives the same result.
    static func lastLine(of range: NSRange, in text: NSString) -> NSRange {
        var end = NSMaxRange(range)
        while end > range.location, [0x0A, 0x0D].contains(text.character(at: end - 1)) { end -= 1 }
        let search = NSRange(location: range.location, length: end - range.location)
        let br = text.rangeOfCharacter(from: .newlines, options: .backwards, range: search)
        let start = br.location == NSNotFound ? range.location : NSMaxRange(br)
        return NSRange(location: start, length: end - start)
    }

    private func style(_ decoration: PreviewDecoration, range: NSRange, in text: NSMutableAttributedString) {
        let role = decoration.role
        text.addAttribute(.markrightRole, value: String(describing: role), range: range)
        switch role {
        case .syntax:
            text.addAttributes([
                .font: PlatformFont.systemFont(ofSize: 0.01),
                .foregroundColor: PlatformColor.clear,
                .markrightHiddenSyntax: true,
            ], range: range)
        case .emphasis:
            addTraits(italic: true, bold: false, range: range, in: text)
        case .strong:
            addTraits(italic: false, bold: true, range: range, in: text)
        case .strikethrough:
            text.addAttribute(.strikethroughStyle, value: NSUnderlineStyle.single.rawValue, range: range)
        case .code:
            text.addAttributes([.font: theme.codeFont, .backgroundColor: theme.codeBackground], range: range)
        case .link, .image:
            text.addAttributes([
                .foregroundColor: theme.linkColor,
                .underlineStyle: NSUnderlineStyle.single.rawValue,
            ], range: range)
        case .heading(let level):
            let scale: CGFloat = [2.0, 1.6, 1.35, 1.2, 1.1, 1.0][max(0, min(level, 6) - 1)]
            text.addAttribute(.font, value: PlatformFont.boldSystemFont(ofSize: theme.font.pointSize * scale), range: range)
        case .fenceMarker, .rule:
            text.addAttributes([.foregroundColor: theme.secondaryColor, .font: theme.codeFont], range: range)
        case .codeBlock:
            text.addAttributes([.font: theme.codeFont, .backgroundColor: theme.codeBackground], range: range)
        case .table, .html, .directive:
            text.addAttribute(.font, value: theme.codeFont, range: range)
        case .tablePipe, .tableDelimiter:
            text.addAttribute(.foregroundColor, value: theme.secondaryColor, range: range)
        case .tableHeader:
            addTraits(italic: false, bold: true, range: range, in: text)
        case .tablePad(let columns):
            // Space after the cell's last character lines up the next pipe.
            text.addAttribute(.kern, value: CGFloat(columns) * columnWidth, range: range)
        case .imageTarget, .includeTarget:
            // Marked by `.markrightRole` above; the host resolves them.
            break
        case .mediaBlock(let count):
            guard theme.mediaBlockHeight > 0, count > 0 else { break }
            let last = Self.lastLine(of: decoration.range, in: text.string as NSString)
            let target = NSIntersectionRange(last, range)
            guard target.length > 0 else { break }
            let paragraph = NSMutableParagraphStyle()
            paragraph.paragraphSpacing = CGFloat(count) * theme.mediaBlockHeight
            text.addAttribute(.paragraphStyle, value: paragraph, range: target)
        }
    }

    private func addTraits(italic: Bool, bold: Bool, range: NSRange, in text: NSMutableAttributedString) {
        text.enumerateAttribute(.font, in: range) { value, sub, _ in
            let font = (value as? PlatformFont) ?? theme.font
            text.addAttribute(.font, value: Self.font(font, italic: italic, bold: bold), range: sub)
        }
    }

    private static func font(_ font: PlatformFont, italic: Bool, bold: Bool) -> PlatformFont {
        #if canImport(AppKit)
        var traits = font.fontDescriptor.symbolicTraits
        if italic { traits.insert(.italic) }
        if bold { traits.insert(.bold) }
        return NSFont(descriptor: font.fontDescriptor.withSymbolicTraits(traits), size: font.pointSize) ?? font
        #else
        var traits = font.fontDescriptor.symbolicTraits
        if italic { traits.insert(.traitItalic) }
        if bold { traits.insert(.traitBold) }
        guard let descriptor = font.fontDescriptor.withSymbolicTraits(traits) else { return font }
        return UIFont(descriptor: descriptor, size: font.pointSize)
        #endif
    }
}
