import Foundation
import MarkrightCore

#if canImport(Darwin)
import Darwin
#endif

/// Reads the images and includes a live preview shows (MRK-70, MRK-R8).
///
/// A scope is one document in one collection folder. It reads only regular
/// files inside the collection, so the preview never fetches from the
/// network and never reads outside the collection:
///
/// - URLs with a scheme (`http:`, `file:`, `data:` and so on), `//host`
///   paths and absolute or `~` paths are refused.
/// - Paths resolve against the document's folder. A `..` that leaves the
///   collection is refused.
/// - Hidden components (a name that starts with `.`) are refused.
/// - Symbolic links are refused at every component. Each component is
///   opened with `O_NOFOLLOW` relative to its parent, so a link swapped in
///   after a check is refused too.
/// - Only regular files of the allowed types and sizes are read. An
///   include is shown as a short excerpt: its own includes and images are
///   not read, so nothing recurses.
public struct LivePreviewMediaScope: Sendable, Equatable {
    /// Why a target is not shown. `message` is a short, user-facing reason.
    public enum Refusal: Error, Equatable, Sendable {
        case remote
        case absolute
        case outsideCollection
        case hidden
        case symbolicLink
        case unsupported
        case notFound
        case notRegularFile
        case tooLarge
        case unreadable
        case snippetNotFound

        public var message: String {
            switch self {
            case .remote: return "Web and other URLs are not loaded."
            case .absolute: return "Only paths inside the collection are shown."
            case .outsideCollection: return "The path leaves the collection."
            case .hidden: return "Hidden files are not shown."
            case .symbolicLink: return "Links to other locations are not followed."
            case .unsupported: return "This file type is not shown."
            case .notFound: return "The file was not found."
            case .notRegularFile: return "The path is not a file."
            case .tooLarge: return "The file is too large to show."
            case .unreadable: return "The file could not be read."
            case .snippetNotFound: return "The snippet was not found in the file."
            }
        }
    }

    public static let imageExtensions: Set<String> = [
        "png", "jpg", "jpeg", "gif", "heic", "tif", "tiff", "webp", "bmp",
    ]
    public static let includeExtensions: Set<String> = ["md", "markdown", "mrk"]

    /// The collection folder. Its own path is trusted as given.
    public let collection: URL
    /// The document's folder, as components below `collection`.
    public let folder: [String]
    public var maxImageBytes = 16 << 20
    public var maxIncludeBytes = 256 << 10
    /// Lines of an include's excerpt.
    public var excerptLines = 12

    /// `document` is the document's path relative to `collection`, for
    /// example `notes/today.mrk`. Returns nil when that path is not inside
    /// the collection.
    public init?(collection: URL, document: String) {
        guard let parts = try? Self.normalize(document.split(separator: "/").map(String.init), from: []),
              !parts.isEmpty
        else { return nil }
        self.collection = collection.standardizedFileURL
        self.folder = Array(parts.dropLast())
    }

    /// The bytes of the image at `target`, as written in the source.
    public func image(_ target: String) -> Result<Data, Refusal> {
        Result {
            let (path, fragment) = try split(target)
            guard fragment == nil else { throw Refusal.unsupported }
            guard let name = path.last, Self.imageExtensions.contains(Self.ext(name)) else {
                throw Refusal.unsupported
            }
            return try read(path, limit: maxImageBytes)
        }.mapError { $0 as? Refusal ?? .unreadable }
    }

    /// A short excerpt of the include at `target` (`path[#snippet=id]`).
    public func include(_ target: String) -> Result<String, Refusal> {
        Result {
            let (path, fragment) = try split(target)
            guard let name = path.last, Self.includeExtensions.contains(Self.ext(name)) else {
                throw Refusal.unsupported
            }
            let data = try read(path, limit: maxIncludeBytes)
            guard let text = String(data: data, encoding: .utf8) else { throw Refusal.unreadable }
            var body = text
            if let fragment {
                guard fragment.hasPrefix("snippet="), fragment.count > "snippet=".count else {
                    throw Refusal.unsupported
                }
                let id = String(fragment.dropFirst("snippet=".count))
                let kind: DocumentKind = Self.ext(name) == "mrk" ? .markright : .markdown
                guard let range = try? MarkrightCore.snippetRange(source: text, kind: kind, id: id),
                      let r = Range(range, in: text)
                else { throw Refusal.snippetNotFound }
                body = String(text[r])
            }
            return excerpt(body)
        }.mapError { $0 as? Refusal ?? .unreadable }
    }

    private func excerpt(_ text: String) -> String {
        var lines = text.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        while lines.last?.isEmpty == true { lines.removeLast() }
        guard lines.count > excerptLines else { return lines.joined(separator: "\n") }
        return lines.prefix(excerptLines).joined(separator: "\n") + "\n…"
    }

    private static func ext(_ name: String) -> String {
        guard let dot = name.lastIndex(of: "."), dot != name.startIndex else { return "" }
        return name[name.index(after: dot)...].lowercased()
    }

    /// The target's components below the collection, and its fragment.
    func split(_ target: String) throws(Refusal) -> ([String], String?) {
        var raw = target
        var fragment: String?
        if let hash = raw.firstIndex(of: "#") {
            fragment = String(raw[raw.index(after: hash)...])
            raw = String(raw[..<hash])
        }
        guard !raw.isEmpty else { throw .unsupported }
        if raw.hasPrefix("//") { throw .remote }
        if let colon = raw.firstIndex(of: ":"),
           let first = raw.first, first.isASCII, first.isLetter,
           raw[..<colon].allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber || "+-.".contains($0)) })
        {
            throw .remote
        }
        if raw.hasPrefix("/") || raw.hasPrefix("~") { throw .absolute }
        guard !raw.contains("?"), !raw.contains("\\") else { throw .unsupported }
        guard let decoded = raw.removingPercentEncoding, !decoded.contains("\0") else { throw .unsupported }
        // A decoded `/` or `..` is still a path separator or a parent.
        let path = try Self.normalize(decoded.split(separator: "/").map(String.init), from: folder)
        guard !path.isEmpty else { throw .notRegularFile }
        return (path, fragment)
    }

    static func normalize(_ parts: [String], from base: [String]) throws(Refusal) -> [String] {
        var out = base
        for part in parts {
            switch part {
            case "", ".": continue
            case "..":
                guard !out.isEmpty else { throw .outsideCollection }
                out.removeLast()
            default:
                guard !part.hasPrefix(".") else { throw .hidden }
                out.append(part)
            }
        }
        return out
    }

    /// Open each component below the collection without following links,
    /// then read the file if it is regular and at most `limit` bytes.
    private func read(_ path: [String], limit: Int) throws(Refusal) -> Data {
        var dir = open(collection.path, O_RDONLY | O_DIRECTORY | O_CLOEXEC)
        guard dir >= 0 else { throw .notFound }
        for name in path.dropLast() {
            let next = openat(dir, name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
            let refusal = next >= 0 ? nil : Self.refusal(errno, at: dir, name)
            close(dir)
            if let refusal { throw refusal }
            dir = next
        }
        let name = path[path.count - 1]
        let fd = openat(dir, name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        let refusal = fd >= 0 ? nil : Self.refusal(errno, at: dir, name)
        close(dir)
        if let refusal { throw refusal }
        defer { close(fd) }
        var info = stat()
        guard fstat(fd, &info) == 0 else { throw .unreadable }
        guard info.st_mode & S_IFMT == S_IFREG else { throw .notRegularFile }
        guard info.st_size <= limit else { throw .tooLarge }
        var data = Data(count: Int(info.st_size))
        var total = 0
        data.withUnsafeMutableBytes { buffer in
            guard let base = buffer.baseAddress else { return }
            while total < buffer.count {
                let n = Darwin.read(fd, base + total, buffer.count - total)
                if n < 0, errno == EINTR { continue }
                guard n > 0 else { break }
                total += n
            }
        }
        return data.prefix(total)
    }

    /// Name the reason an `openat` of `name` in `dir` failed. The entry
    /// itself is checked without following it, so a link always reads as
    /// a link whatever error the open gave.
    private static func refusal(_ error: Int32, at dir: Int32, _ name: String) -> Refusal {
        var info = stat()
        if fstatat(dir, name, &info, AT_SYMLINK_NOFOLLOW) == 0 {
            switch info.st_mode & S_IFMT {
            case S_IFLNK: return .symbolicLink
            case S_IFREG, S_IFDIR: return error == ENOTDIR || error == EISDIR ? .notRegularFile : .unreadable
            default: return .notRegularFile
            }
        }
        return error == ENOENT || error == ENOTDIR ? .notFound : .unreadable
    }
}
