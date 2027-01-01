// Checks tergi's tokens for Swift files against the parser of
// swift-syntax.
//
// Usage: swift-check compare <work>
//        swift-check generate <directory> <cases> <seed>
//        swift-check tokens <file>
//
// `compare` reads <work>/files.txt and the tokens that tergi wrote to
// <work>/tokens, parses each file, works out which color each byte should
// get from the parser's tokens and trivia, and compares that with tergi's
// color for the byte. Bytes of white space aren't compared, since their
// color doesn't show. It also checks that each identifier starts and ends
// in the same place, since identifiers get their colors from their names.
//
// The parser turns contextual keywords, such as `get` in an accessor or
// `some` before a type, into keyword tokens where it reads them as
// keywords, and reserved words used as argument labels, as in
// `f(for: x)`, into identifiers. So this checks tergi's guesses about
// those too. At the end it lists the words whose color tergi got wrong
// most often. It prints the first few disagreements, and writes all of
// them to <work>/disagreements.txt.
//
// The files in a directory called `texts` are random texts that
// `generate` wrote. They're mostly not Swift, so the parser's keywords
// mean little there. Instead they're checked against swift-syntax's
// lexer alone: which bytes are comments, strings, numbers and so on, and
// where names start and end. `generate` writes <cases> of them to
// <directory>, picked with <seed>.
//
// A byte order mark at the start of a file is left out before
// swift-syntax reads it. The compiler's own lexer and tergi take the text
// after the mark for the start of the file, but swift-syntax doesn't: a
// `#!` there isn't a shebang line to it, and a `/` can't start a regex
// literal.
//
// `tokens` prints the lexer's tokens for a file, and then the parser's,
// to help find out why tergi disagrees with them.

import Foundation
@_spi(Testing) @_spi(RawSyntax) import SwiftParser
@_spi(RawSyntax) import SwiftSyntax

enum Kind: String {
  case Comment, String, Escape, Number, Constant, Keyword, `Type`, Attribute, Lifetime
  case Operator, Punctuation, Identifier
}

/// What a byte should be. `any` is for bytes whose color we don't check,
/// such as those of tokens the parser couldn't read.
enum Want: Equatable {
  case kind(Kind)
  /// One of several kinds, for random texts.
  case oneOf([Kind])
  case plain
  case any

  func allows(_ got: Want) -> Bool {
    switch (self, got) {
    case (.any, _): return true
    case (.oneOf(let ks), .kind(let k)): return ks.contains(k)
    case (.kind(.String), .kind(.Escape)): return true
    default: return self == got
    }
  }
}

// Only the first few disagreements are printed, so that one bug doesn't
// bury the others.
let maxShown = 40

/// The color of a token's text, from its kind and where it is in the tree.
func expected(_ token: TokenSyntax) -> Want {
  if isAttributeName(token) {
    return .kind(.Attribute)
  }
  switch token.tokenKind {
  case .keyword(let k):
    switch k {
    case .true, .false, .nil: return .kind(.Constant)
    default: return .kind(.Keyword)
    }
  case .identifier, .dollarIdentifier:
    if token.text.hasPrefix("<#") { return .any }
    if isMacroName(token) { return .kind(.Keyword) }
    return .kind(.Identifier)
  case .wildcard: return .kind(.Keyword)
  case .integerLiteral, .floatLiteral: return .kind(.Number)
  case .stringQuote, .multilineStringQuote, .singleQuote, .stringSegment:
    return .kind(.String)
  case .rawStringPoundDelimiter:
    return token.parent?.is(ExpressionSegmentSyntax.self) == true ? .kind(.Punctuation) : .kind(.String)
  case .regexSlash, .regexPoundDelimiter, .regexLiteralPattern: return .kind(.String)
  case .backslash:
    return token.parent?.is(ExpressionSegmentSyntax.self) == true ? .kind(.Punctuation) : .kind(.Operator)
  case .leftParen, .rightParen:
    return .kind(.Punctuation)
  case .poundIf, .poundElse, .poundElseif, .poundEndif, .poundSourceLocation, .poundAvailable,
    .poundUnavailable:
    return .kind(.Keyword)
  case .pound:
    return isMacroName(token) ? .kind(.Keyword) : .kind(.Punctuation)
  case .atSign: return .kind(.Attribute)
  case .binaryOperator, .prefixOperator, .postfixOperator, .equal, .arrow, .exclamationMark,
    .postfixQuestionMark, .infixQuestionMark, .prefixAmpersand, .leftAngle, .rightAngle, .ellipsis:
    return .kind(.Operator)
  case .period, .colon, .colonColon, .comma, .semicolon, .leftBrace, .rightBrace, .leftSquare,
    .rightSquare, .backtick:
    return .kind(.Punctuation)
  case .shebang: return .kind(.Comment)
  case .unknown, .endOfFile: return .any
  }
}

/// Whether the token is the `#` or the name of a freestanding macro, such
/// as `#selector` or `#Preview`.
func isMacroName(_ token: TokenSyntax) -> Bool {
  if let m = token.parent?.as(MacroExpansionExprSyntax.self) {
    return token.id == m.pound.id || token.id == m.macroName.id
  }
  if let m = token.parent?.as(MacroExpansionDeclSyntax.self) {
    return token.id == m.pound.id || token.id == m.macroName.id
  }
  return false
}

/// Whether the token is part of an attribute's name, such as `@objc` or
/// `@Foo.Bar`, but not its generic arguments.
func isAttributeName(_ token: TokenSyntax) -> Bool {
  var node: Syntax = Syntax(token)
  while let parent = node.parent {
    if parent.is(GenericArgumentClauseSyntax.self) { return false }
    if let attr = parent.as(AttributeSyntax.self) {
      return node.id == attr.atSign.id || node.id == attr.attributeName.id
    }
    // Only types and their tokens can be part of the name.
    if !parent.is(TypeSyntax.self) { return false }
    node = parent
  }
  return false
}

/// The color of a token from swift-syntax's lexer alone. Words can be
/// keywords or names, and a `#` can start a macro, so those can have
/// several colors.
func expectedFromLexer(_ kind: RawTokenKind, _ text: SyntaxText) -> Want {
  switch kind {
  case .keyword, .identifier, .dollarIdentifier, .wildcard:
    if text.hasPrefix("<#") { return .any }
    return .oneOf([.Identifier, .Keyword, .Constant, .Attribute])
  // tergi reads the periods of a version, as in `macOS 10.15`, as
  // punctuation.
  case .integerLiteral, .floatLiteral: return .oneOf([.Number, .Punctuation])
  case .stringQuote, .multilineStringQuote, .singleQuote, .stringSegment:
    return .oneOf([.String, .Escape])
  case .regexSlash, .regexPoundDelimiter, .regexLiteralPattern: return .oneOf([.String, .Escape])
  // These can be part of a string or of an interpolation in one, or a key
  // path.
  case .rawStringPoundDelimiter: return .oneOf([.String, .Punctuation])
  case .backslash: return .oneOf([.Operator, .Punctuation])
  case .poundIf, .poundElse, .poundElseif, .poundEndif, .poundSourceLocation, .poundAvailable,
    .poundUnavailable:
    return .kind(.Keyword)
  case .pound: return .oneOf([.Punctuation, .Keyword])
  case .atSign: return .kind(.Attribute)
  case .binaryOperator, .prefixOperator, .postfixOperator, .equal, .arrow, .exclamationMark,
    .postfixQuestionMark, .infixQuestionMark, .prefixAmpersand, .leftAngle, .rightAngle, .ellipsis:
    // tergi reads the periods in a key path such as `\.?` on their own.
    return text.contains(UInt8(ascii: ".")) ? .oneOf([.Operator, .Punctuation]) : .kind(.Operator)
  // A period can be part of the name of an attribute, as in `@A.B`.
  case .period: return .oneOf([.Punctuation, .Attribute])
  case .colon, .colonColon, .comma, .semicolon, .leftBrace, .rightBrace, .leftSquare, .rightSquare,
    .leftParen, .rightParen, .backtick:
    return .kind(.Punctuation)
  case .shebang: return .kind(.Comment)
  case .unknown, .endOfFile: return .any
  }
}

/// The colors of the bytes of random text, and the names in it, from
/// swift-syntax's lexer.
func lexerColors(_ src: [UInt8]) -> ([Want], Set<Swift.Range<Int>>) {
  var want = [Want](repeating: .plain, count: src.count)
  var words = Set<Swift.Range<Int>>()
  src.withUnsafeBufferPointer { buf in
    let tracker = UnsafeMutablePointer<LookaheadTracker>.allocate(capacity: 1)
    tracker.initialize(to: LookaheadTracker())
    defer { tracker.deallocate() }
    var lexemes = Lexer.tokenize(buf, lookaheadTracker: tracker, experimentalFeatures: [])
    var offset = 0
    while let lexeme = lexemes.next() {
      let text = lexeme.textRange
      func trivia(_ from: Int, _ to: Int, _ position: TriviaPosition) {
        var pos = from
        let raw = SyntaxText(rebasing: lexeme.wholeText[(from - offset)..<(to - offset)])
        for piece in TriviaParser.parseTrivia(raw, position: position) {
          let len = piece.byteLength
          switch piece {
          case .lineComment, .blockComment, .docLineComment, .docBlockComment:
            for i in pos..<pos + len { want[i] = .kind(.Comment) }
          case .backslashes, .pounds:
            for i in pos..<pos + len { want[i] = .kind(.Escape) }
          case .unexpectedText:
            for i in pos..<pos + len { want[i] = .any }
          default:
            break
          }
          pos += len
        }
      }
      trivia(offset, offset + text.lowerBound, .leading)
      let s = offset + text.lowerBound
      let e = offset + text.upperBound
      let w = expectedFromLexer(lexeme.rawTokenKind, SyntaxText(rebasing: lexeme.wholeText[text]))
      for i in s..<e { want[i] = w }
      switch lexeme.rawTokenKind {
      case .keyword, .identifier, .dollarIdentifier, .wildcard: words.insert(s..<e)
      default: break
      }
      trivia(e, offset + lexeme.byteLength, .trailing)
      offset += lexeme.byteLength
      if lexeme.rawTokenKind == .endOfFile { break }
    }
  }
  return (want, words)
}

func kindName(_ w: Want) -> String {
  switch w {
  case .kind(let k): return k.rawValue
  case .oneOf(let ks): return ks.map(\.rawValue).joined(separator: " or ")
  case .plain: return "nothing"
  case .any: return "anything"
  }
}

func isSpace(_ b: UInt8) -> Bool {
  b == 0x20 || b == 0x09 || b == 0x0A || b == 0x0D || b == 0x0B || b == 0x0C
}

struct Range: Equatable {
  var start: Int
  var end: Int
}

/// The colors of the bytes of a file, and its names, from swift-syntax's
/// parser, and whether the parser found errors.
func parserColors(_ src: [UInt8]) -> ([Want], [Range], Bool) {
  var want = [Want](repeating: .plain, count: src.count)
  var wantIdents: [Range] = []
  let tree = src.withUnsafeBufferPointer { Parser.parse(source: $0) }

  func fill(_ r: Swift.Range<Int>, _ w: Want) {
    for i in r { want[i] = w }
  }
  func trivia(_ t: Trivia, from start: Int) {
    var pos = start
    for piece in t {
      let len = piece.sourceLength.utf8Length
      switch piece {
      case .lineComment, .blockComment, .docLineComment, .docBlockComment:
        fill(pos..<pos + len, .kind(.Comment))
      // The backslash and pounds before a line break that a multi-line
      // string leaves out. tergi colors them as an escape.
      case .backslashes, .pounds:
        fill(pos..<pos + len, .kind(.Escape))
      case .unexpectedText:
        fill(pos..<pos + len, .any)
      default:
        break
      }
      pos += len
    }
  }
  for token in tree.tokens(viewMode: .sourceAccurate) {
    let start = token.position.utf8Offset
    trivia(token.leadingTrivia, from: start)
    let s = token.positionAfterSkippingLeadingTrivia.utf8Offset
    let e = token.endPositionBeforeTrailingTrivia.utf8Offset
    let w = expected(token)
    fill(s..<e, w)
    if w == .kind(.Identifier) { wantIdents.append(Range(start: s, end: e)) }
    trivia(token.trailingTrivia, from: e)
  }
  return (want, wantIdents, tree.hasError)
}

/// Pieces of Swift that start or end comments, strings, regex literals
/// and other tokens, for random texts.
let pieces = [
  "\"", "\"\"\"", "#\"", "\"#", "##\"", "\"##", "#\"\"\"", "\"\"\"#", "'", "\\(", "\\#(", "\\##(",
  ")", "(", "\\", "\\n", "\\#n", "\\u{41}", "\\u{", "\\u{110000}", "\\q", "\\ ", "/", "/*", "*/", "//",
  "///", "#/", "/#", "##/", "/##", "\n", "\r\n", "\r", " ", "  ", "\t", "`", "a", "x1", "$0", "$x", "$",
  "_", "0", "1", "0x", "0o", "0b", "1.5", "e", "e-", "p", "p+", ".", "..", "...", "..<", "?", "!", "?.",
  "try", "func", "operator", "return", "true", "self", "in", "case", "=", "+", "-", "*", "&", "|", "^",
  "~", "<", ">", "[", "]", "{", "}", ",", ";", ":", "::", "@", "@objc", "#if", "#else", "#endif",
  "#available", "#sourceLocation", "#selector", "#", "#!", "<#a#>", "<#", "#>", "é", "中", "🦀",
  "\u{301}", "→", "≥", "©", "\u{201C}", "\u{201D}", "\u{A0}", "\u{FEFF}", "\u{B}", "\u{0}", "\u{7F}",
]

/// A small random number generator, so that the texts only depend on the
/// seed. This is SplitMix64.
struct Rng {
  var state: UInt64

  mutating func next() -> UInt64 {
    state &+= 0x9e37_79b9_7f4a_7c15
    var z = state
    z = (z ^ (z >> 30)) &* 0xbf58_476d_1ce4_e5b9
    z = (z ^ (z >> 27)) &* 0x94d0_49bb_1331_11eb
    return z ^ (z >> 31)
  }

  mutating func below(_ n: Int) -> Int {
    Int(next() % UInt64(n))
  }
}

func generate(_ dir: String, _ cases: Int, _ seed: UInt64) throws {
  try FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
  var rng = Rng(state: seed)
  for i in 0..<cases {
    let len = 1 + rng.below(30)
    let text = (0..<len).map { _ in pieces[rng.below(pieces.count)] }.joined()
    try text.write(toFile: "\(dir)/\(i).swift", atomically: false, encoding: .utf8)
  }
}

/// Print the lexer's and the parser's tokens for a file.
func printTokens(_ path: String) throws {
  let src = [UInt8](try Data(contentsOf: URL(fileURLWithPath: path)))
  print("Lexer:")
  src.withUnsafeBufferPointer { buf in
    let tracker = UnsafeMutablePointer<LookaheadTracker>.allocate(capacity: 1)
    tracker.initialize(to: LookaheadTracker())
    defer { tracker.deallocate() }
    var lexemes = Lexer.tokenize(buf, lookaheadTracker: tracker, experimentalFeatures: [])
    var offset = 0
    while let lexeme = lexemes.next() {
      let r = lexeme.textRange
      let text = String(syntaxText: SyntaxText(rebasing: lexeme.wholeText[r]))
      print("  \(offset + r.lowerBound) \(offset + r.upperBound) \(lexeme.rawTokenKind) \(text.debugDescription)")
      offset += lexeme.byteLength
      if lexeme.rawTokenKind == .endOfFile { break }
    }
  }
  print("Parser:")
  let tree = src.withUnsafeBufferPointer { Parser.parse(source: $0) }
  for token in tree.tokens(viewMode: .sourceAccurate) {
    let s = token.positionAfterSkippingLeadingTrivia.utf8Offset
    let e = token.endPositionBeforeTrailingTrivia.utf8Offset
    print("  \(s) \(e) \(token.tokenKind) \(kindName(expected(token)))")
  }
}

let args = CommandLine.arguments
if args.count == 3, args[1] == "tokens" {
  try printTokens(args[2])
  exit(0)
}
if args.count == 5, args[1] == "generate", let cases = Int(args[3]), let seed = UInt64(args[4]) {
  try generate(args[2], cases, seed)
  exit(0)
}
guard args.count == 3, args[1] == "compare" else {
  FileHandle.standardError.write(
    """
    usage: swift-check compare <work>
           swift-check generate <directory> <cases> <seed>
           swift-check tokens <file>

    """
      .data(using: .utf8)!)
  exit(2)
}
let work = args[2]
let list = try String(contentsOfFile: "\(work)/files.txt", encoding: .utf8)

var files = 0
var bytes = 0
var skipped = 0
var bad = 0
var badFiles = 0
var withErrors = 0
var wordCounts: [String: Int] = [:]
var all = ""

for (n, line) in list.split(separator: "\n", omittingEmptySubsequences: false).enumerated() {
  if line.isEmpty { continue }
  let path = line.split(separator: "\t", maxSplits: 1).last.map(String.init) ?? String(line)
  let file = [UInt8](try Data(contentsOf: URL(fileURLWithPath: path)))
  let mark = file.starts(with: [0xEF, 0xBB, 0xBF]) ? 3 : 0
  let src = [UInt8](file[mark...])
  guard let toks = try? String(contentsOfFile: "\(work)/tokens/\(n).tok", encoding: .utf8) else {
    // tergi only lexes UTF-8, so it writes no tokens for other files.
    if String(validating: src, as: UTF8.self) != nil {
      print("\(path): tergi wrote no tokens for it")
      bad += 1
      badFiles += 1
    } else {
      skipped += 1
    }
    continue
  }
  files += 1
  bytes += src.count
  let random = path.contains("/texts/")

  var want = [Want](repeating: .plain, count: src.count)
  var wantIdents: [Range] = []
  var lexerWords = Set<Swift.Range<Int>>()
  if random {
    (want, lexerWords) = lexerColors(src)
  } else {
    let errors: Bool
    (want, wantIdents, errors) = parserColors(src)
    if errors { withErrors += 1 }
  }

  var got = [Want](repeating: .plain, count: src.count)
  var gotIdents: [Range] = []
  for tl in toks.split(separator: "\n") {
    let f = tl.split(separator: " ")
    guard f.count == 3, let from = Int(f[0]), let to = Int(f[1]),
      let k = Kind(rawValue: String(f[2])), mark <= from, from <= to, to <= file.count
    else {
      print("\(work)/tokens/\(n).tok: bad line \(tl)")
      exit(1)
    }
    let s = from - mark
    let e = to - mark
    for i in s..<e { got[i] = .kind(k) }
    if k == .Identifier { gotIdents.append(Range(start: s, end: e)) }
  }

  let badBefore = bad
  var i = 0
  while i < src.count {
    let ok = isSpace(src[i]) || want[i].allows(got[i])
    if ok {
      i += 1
      continue
    }
    bad += 1
    let ls = (src[..<i].lastIndex(of: 0x0A) ?? -1) + 1
    let le = src[i...].firstIndex(of: 0x0A) ?? src.count
    // Count the word at i, to show which words tergi gets wrong.
    var ws = i
    var we = i
    while ws > ls, isWordByte(src[ws - 1]) { ws -= 1 }
    while we < le, isWordByte(src[we]) { we += 1 }
    let word = String(decoding: src[ws..<max(we, i + 1)], as: UTF8.self)
    wordCounts["\(word) (\(kindName(want[i])), not \(kindName(got[i])))", default: 0] += 1
    let lineNo = src[..<ls].filter { $0 == 0x0A }.count + 1
    let msg = """
      \(path):\(lineNo):\(i - ls + 1): swift-syntax wants \(kindName(want[i])), tergi has \(kindName(got[i]))
          \(String(decoding: src[ls..<le], as: UTF8.self))

      """
    all += msg
    if bad <= maxShown {
      print(msg, terminator: "")
    }
    // One disagreement per line is enough.
    i = le + 1
  }

  if random {
    // Each of tergi's names must be a word to the lexer.
    if let r = gotIdents.first(where: { !lexerWords.contains($0.start..<$0.end) }) {
      bad += 1
      let lineNo = src[..<r.start].filter { $0 == 0x0A }.count + 1
      let msg =
        "\(path):\(lineNo): tergi's name \"\(String(decoding: src[r.start..<r.end], as: UTF8.self))\" isn't a word to the lexer"
      all += msg + "\n"
      if bad <= maxShown { print(msg) }
    }
  } else if wantIdents != gotIdents {
    bad += 1
    let msg = showIdents(path, src, wantIdents, gotIdents)
    all += msg + "\n"
    if bad <= maxShown {
      print(msg)
    }
  }
  if bad > badBefore { badFiles += 1 }
}

func isWordByte(_ b: UInt8) -> Bool {
  (b >= 0x30 && b <= 0x39) || (b >= 0x41 && b <= 0x5A) || (b >= 0x61 && b <= 0x7A) || b == 0x5F
    || b >= 0x80
}

func showIdents(_ path: String, _ src: [UInt8], _ want: [Range], _ got: [Range]) -> String {
  let len = min(want.count, got.count)
  var i = 0
  while i < len && want[i] == got[i] { i += 1 }
  var msg = "\(path): identifiers differ, swift-syntax has \(want.count) and tergi \(got.count)"
  if i < len {
    let lineNo = src[..<want[i].start].filter { $0 == 0x0A }.count + 1
    let w = String(decoding: src[want[i].start..<want[i].end], as: UTF8.self)
    let g = String(decoding: src[got[i].start..<got[i].end], as: UTF8.self)
    msg += ". The first difference is on line \(lineNo), where swift-syntax has \"\(w)\" and tergi \"\(g)\""
  }
  return msg
}

try all.write(toFile: "\(work)/disagreements.txt", atomically: true, encoding: .utf8)
if !wordCounts.isEmpty {
  print("The words tergi colors wrong most often:")
  for (word, count) in wordCounts.sorted(by: { $0.value > $1.value }).prefix(30) {
    print("  \(count)\t\(word)")
  }
}
print("\(files) files (\(bytes) bytes) compared, \(skipped) skipped because they aren't UTF-8")
print("swift-syntax found errors in \(withErrors) of them")
print("\(bad) disagreements in \(badFiles) files")
exit(bad > 0 ? 1 : 0)
