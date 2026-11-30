// Checks tergi's Scala tokens against the scanner and parser of Scala 3.
// Usage: Compare <class path> <work>
//    or: Compare generate <dir> <cases> <seed>
//
// The compiler parses each file in <work>/files.txt, with a scanner that
// records each token the parser reads. From those we work out the color
// that each byte should get, and compare it with the color that tergi
// gave the byte in <work>/tokens. Comments are the text between tokens
// that isn't white space. Escapes count as strings, since the scanner
// doesn't mark them. We also check that each identifier starts and ends
// in the same place, since identifiers get their colors from their names.
//
// Soft keywords, such as `using`, `inline` and `derives`, are identifiers
// to the scanner. Where the parser reads one as a keyword, it makes no
// tree for it, so a soft keyword has to be a keyword in tergi's tokens
// exactly where no tree names it. An `@` starts an annotation where the
// trees have one, and binds a name to a pattern elsewhere.
//
// The parser reads XML literals itself, so the text of XML is only checked
// for where it ends. The Scala code in its braces is checked as usual.
//
// Files that the parser rejects are only counted, since the tests of the
// compiler hold many files with errors on purpose. Scala 2's files are
// parsed with `-source:3.0-migration`, which accepts more of its syntax.
//
// The random texts that `generate` writes are mostly not programs, so the
// scanner reads them on its own, up to its first error or XML literal.
// There, soft keywords can be keywords or not, and `@` can start an
// annotation or not.
//
// With DEBUG set, it prints the tokens of each file, and with REJECTED
// set, why the parser rejects each file it rejects. The package is the
// compiler's, so that this can read the modifiers of trees.

package dotty.tools.dotc.tergicheck

import java.nio.ByteBuffer
import java.nio.charset.{CharacterCodingException, CodingErrorAction, StandardCharsets}
import java.nio.file.{Files, Path, Paths}
import scala.collection.mutable
import scala.collection.mutable.ArrayBuffer
import scala.jdk.CollectionConverters.*
import scala.util.Random

import dotty.tools.dotc.CompilationUnit
import dotty.tools.dotc.ast.untpd
import dotty.tools.dotc.ast.untpd.*
import dotty.tools.dotc.core.Contexts.*
import dotty.tools.dotc.parsing.Parsers.Parser
import dotty.tools.dotc.parsing.Scanners.{Scanner, TokenData}
import dotty.tools.dotc.parsing.Tokens
import dotty.tools.dotc.parsing.Tokens.*
import dotty.tools.dotc.reporting.StoreReporter
import dotty.tools.dotc.util.{Chars, SourceFile}

/** A token that the scanner read, where it starts, and where the token
 *  before it ended. */
case class Rec(token: Int, offset: Int, lastOffset: Int, name: String | Null)

/** What the scanner of the parser recorded for the file being parsed. */
object Recording:
  val toks = ArrayBuffer[Rec]()
  /** Where each XML literal starts and ends. */
  val xml = ArrayBuffer[(Int, Int)]()
  def clear(): Unit =
    toks.clear()
    xml.clear()
  def record(s: Scanner): Unit =
    if !Virtual.contains(s.token) then
      val last = toks.lastOption
      if last.forall(r => r.offset != s.offset || r.token != s.token) then
        val n = s.name
        toks += Rec(s.token, s.offset, s.lastOffset, if n == null then null else n.toString)

val Virtual = Set(NEWLINE, NEWLINES, INDENT, OUTDENT, ENDlambda, EMPTY)

class RecordingScanner(source: SourceFile)(using Context) extends Scanner(source):
  override def nextToken(): Unit =
    super.nextToken()
    Recording.record(this)

  // The parser calls this at the end of an XML literal, and at the start
  // of the Scala code in its braces.
  override def resume(lastTokenData: TokenData): Unit =
    if lastTokenData.token == XMLSTART then
      Recording.xml += ((lastTokenData.offset, charOffset - 1))
    super.resume(lastTokenData)

class RecordingParser(source: SourceFile)(using Context) extends Parser(source):
  override val in: Scanner = new RecordingScanner(source)

/** What the parser makes of a file: the offsets of names and of the `@`s
 *  of annotations. */
case class Names(names: mutable.Set[Int], annotations: mutable.Set[Int])

object Compare:
  val Examples = sys.env.getOrElse("EXAMPLES", "8").toInt

  /** The words that can be keywords where no tree names them. */
  val Soft = Set(
    "as", "consume", "derives", "end", "erased", "except", "extension", "infix", "initially",
    "inline", "into", "mut", "only", "opaque", "open", "rd", "throws", "tracked", "transparent",
    "update", "uses", "using")

  /** A color that tergi never gives, for text between tokens that is
   *  neither white space nor a comment. */
  val Stray = "stray text"

  /** Any color is fine here, as in the text of XML. */
  val Any = "*"

  val differences = mutable.LinkedHashMap[String, ArrayBuffer[String]]()
  val known = mutable.LinkedHashMap[String, Int]()
  var compared, differing, rejected, notUtf8, softWords, texts, textErrors = 0
  /** The files that the parser accepted and rejected, by corpus. */
  val perCorpus = mutable.LinkedHashMap[String, Array[Int]]()
  /** Where the scanner first reported an error in a random text. */
  var firstError = Int.MaxValue

  def note(key: String, example: String): Unit =
    differences.getOrElseUpdate(key, ArrayBuffer()) += example

  def context(classpath: String, migration: Boolean): Context =
    val base = new ContextBase
    val ctx = base.initialCtx.fresh
    ctx.setSetting(ctx.settings.encoding, "UTF8")
    ctx.setSetting(ctx.settings.classpath, classpath)
    if migration then ctx.setSetting(ctx.settings.source, "3.0-migration")
    base.initialize()(using ctx)
    ctx

  def main(args: Array[String]): Unit =
    if args(0) == "generate" then
      generate(Paths.get(args(1)), args(2).toInt, args(3).toLong)
      return
    dotty.tools.dotc.parsing.Scanners // initialize the keywords
    val classpath = args(0)
    val work = Paths.get(args(1))
    val scala3 = context(classpath, migration = false)
    val scala2 = context(classpath, migration = true)
    val decoder = StandardCharsets.UTF_8.newDecoder()
      .onMalformedInput(CodingErrorAction.REPORT)
      .onUnmappableCharacter(CodingErrorAction.REPORT)
    val lines = Files.readAllLines(work.resolve("files.txt")).asScala.filter(_.nonEmpty)
    for (line, n) <- lines.zipWithIndex do
      val path = Paths.get(line.substring(line.indexOf('\t') + 1))
      val rel = work.toAbsolutePath.relativize(path.toAbsolutePath).toString
      val bytes = Files.readAllBytes(path)
      val text =
        try Some(decoder.decode(ByteBuffer.wrap(bytes)).toString)
        catch case _: CharacterCodingException => None
      val tok = work.resolve("tokens").resolve(s"$n.tok")
      text match
        case None => notUtf8 += 1
        case Some(text) if !Files.exists(tok) =>
          differing += 1
          println(s"$rel: tergi wrote no tokens for it")
        case Some(text) if path.toString.contains("/texts/") =>
          texts += 1
          val reporter = StoreReporter(null)
          given Context = scala3.fresh.setReporter(reporter)
          val limit = scan(text, path.toString, reporter)
          if limit < text.length then textErrors += 1
          if !check(rel, text, bytes, None, limit, Files.readString(tok), migration = false) then
            differing += 1
        case Some(text) =>
          firstError = Int.MaxValue
          val migration = path.toString.contains("/corpus/scala2/")
          given Context = (if migration then scala2 else scala3).fresh.setReporter(StoreReporter(null))
          val corpus = path.toString.split("/corpus/").last.takeWhile(_ != '/')
          val counts = perCorpus.getOrElseUpdate(corpus, Array(0, 0))
          parse(text, path.toString) match
            case None =>
              rejected += 1
              counts(1) += 1
            case Some(names) =>
              compared += 1
              counts(0) += 1
              if !check(rel, text, bytes, Some(names), text.length, Files.readString(tok), migration) then
                differing += 1

    println("A soft keyword that the parser reads as a keyword is a Keyword; other soft words are Identifiers.")
    differences.toSeq.sortBy(-_._2.size).foreach: (key, examples) =>
      println(s"${examples.size} times: $key")
      examples.take(Examples).foreach(x => println(s"    $x"))
    known.foreach((why, n) => println(s"known difference in $n files: $why"))
    perCorpus.foreach((name, counts) => println(s"$name: ${counts(0)} parsed, ${counts(1)} rejected"))
    println(
      s"${lines.size} files: ${compared + texts} compared, $differing differ, " +
      s"$rejected rejected by the parser, $notUtf8 not UTF-8; $softWords soft words checked; " +
      s"$texts random texts, $textErrors of them read up to an error")
    sys.exit(if differing > 0 then 1 else 0)

  /** Parse a file and record its tokens. None if the parser rejects it. */
  def parse(text: String, path: String)(using outer: Context): Option[Names] =
    Recording.clear()
    val source = SourceFile.virtual(path, text)
    // Each file needs a compilation unit of its own, since a language
    // import such as `captureChecking` sets a flag in it.
    given ctx: Context = outer.fresh.setCompilationUnit(CompilationUnit(source, mustExistIfNotNull = false))
    val tree =
      try RecordingParser(source).parse()
      catch case _: (Exception | StackOverflowError) => return None
    if ctx.reporter.hasErrors then
      if sys.env.contains("REJECTED") then
        val e = ctx.reporter.asInstanceOf[StoreReporter].removeBufferedMessages.head
        println(s"$path:${e.pos.line + 1}: ${e.msg.message.linesIterator.next()}")
      return None
    val names = mutable.HashSet[Int]()
    val annotations = mutable.HashSet[Int]()
    object walker extends UntypedTreeTraverser:
      def annotation(a: Tree)(using Context): Unit =
        if a.span.exists then annotations += a.span.start
        traverse(a)
      // A tree names the word at an offset if its name is there. The
      // point of a parameter can be at a modifier before its name.
      def name(offset: Int, name: Any): Unit =
        val s = name.toString
        val end = offset + s.length
        val whole = end >= text.length || s.isEmpty || {
          val c = text.codePointAt(end)
          if Chars.isIdentifierStart(s.codePointAt(0)) then !Chars.isIdentifierPart(c)
          else !Chars.isOperatorPart(c)
        }
        if text.startsWith(s, offset) && whole then names += offset
      def traverse(tree: Tree)(using Context): Unit =
        // Synthetic trees, such as the empty package, take no room.
        if tree.span.exists && !tree.span.isZeroExtent && !tree.span.isSynthetic then
          tree match
            case t: Ident => name(t.span.start, t.name)
            case t: Bind => name(t.span.start, t.name)
            case t: NamedArg => name(t.span.start, t.name)
            case _ =>
          tree match
            case t: NameTree => name(t.span.point, t.name)
            case _ =>
        tree match
          case t: MemberDef => t.rawMods.annotations.foreach(annotation)
          case t: PatDef => t.mods.annotations.foreach(annotation)
          case Annotated(_, annot) => annotation(annot)
          case This(qual) => traverse(qual)
          case Super(_, mix) => traverse(mix)
          case t: ImportOrExport => t.selectors.foreach(traverse)
          case _ =>
        traverseChildren(tree)
    walker.traverse(tree)
    Some(Names(names, annotations))

  /** Read a text with the scanner alone, and record its tokens. Returns
   *  where the scanner first reported an error or met XML, up to which
   *  the tokens are compared. */
  def scan(text: String, path: String, reporter: StoreReporter)(using outer: Context): Int =
    Recording.clear()
    val source = SourceFile.virtual(path, text)
    given Context = outer.fresh.setCompilationUnit(CompilationUnit(source, mustExistIfNotNull = false))
    val s = new Scanner(source)
    Recording.record(s)
    var steps = 0
    while s.token != EOF && steps < 4 * text.length + 100 do
      s.nextToken()
      Recording.record(s)
      steps += 1
    val errors = reporter.removeBufferedMessages.filter(_.level == dotty.tools.dotc.interfaces.Diagnostic.ERROR)
    val first = errors.map(_.pos.point).minOption.getOrElse(text.length)
    firstError = first
    val xml = Recording.toks.find(_.token == XMLSTART).map(_.offset).getOrElse(text.length)
    // Stop before the token that the first error is in, and before the
    // token before an erroneous one, whose end can be off.
    val start = Recording.toks.filter(_.offset <= first).lastOption.map(_.offset).getOrElse(0)
    val bad = Recording.toks.indexWhere(_.token == ERROR)
    val beforeBad = if bad < 0 then text.length else if bad == 0 then 0 else Recording.toks(bad - 1).offset
    // The scanner recovers from an unclosed string on several lines in
    // ways that depend on more than the text, so stop before its quotes.
    val unclosed = errors.filter(_.msg.message.contains("unclosed multi-line string")).map: e =>
      val q = math.max(text.lastIndexOf("\"\"\"", e.pos.point), text.lastIndexOf("\'\'\'", e.pos.point))
      var i = math.max(q, 0)
      while i > 0 && Chars.isIdentifierPart(text.charAt(i - 1)) do i -= 1
      i
    val limit = (Seq(first, xml, beforeBad, if first < text.length then start else text.length) ++ unclosed).min
    if !Recording.toks.lastOption.exists(_.token == EOF) then
      Recording.toks += Rec(EOF, text.length, text.length, null)
    limit

  val keywordStrings: Map[String, Int] =
    Tokens.keywords.toList.flatMap(t => Option(Tokens.tokenString(t)).map(_ -> t)).toMap

  /** The color that a word in a quote, such as `'x`, should get. */
  def wordKind(name: String): String =
    keywordStrings.get(name) match
      case Some(TRUE | FALSE | NULL) => "Constant"
      case Some(END) => "Identifier"
      case Some(_) if Chars.isIdentifierStart(name.codePointAt(0)) => "Keyword"
      case _ => if Chars.isIdentifierStart(name.codePointAt(0)) then "Identifier" else "Operator"

  /** Whether a byte's color agrees with one or more colors, separated by
   *  `|`. Escapes count as strings. */
  def agrees(want: String | Null, got: String | Null): Boolean =
    want == got || want == Any
    || want != null && want.split('|').exists(w => w == got || (w == "String" && got == "Escape"))

  /** Whether tergi's tokens agree with the compiler's on one file, before
   *  the char offset `limit`. Without trees, soft keywords and `@`s can
   *  have either color. */
  def check(
    file: String, src: String, data: Array[Byte], tree: Option[Names], limit: Int, tokFile: String,
    migration: Boolean,
  ): Boolean =
    // The byte offset of each char offset in src.
    val byteAt = new Array[Int](src.length + 1)
    var b = 0
    for i <- 0 to src.length do
      byteAt(i) = b
      if i < src.length then
        val c = src.charAt(i)
        b += (if c < 0x80 then 1 else if c < 0x800 then 2 else if Character.isSurrogate(c) then 2 else 3)

    val toks = Recording.toks.toIndexedSeq
    val n = toks.size - 1 // without EOF
    def named(off: Int) = tree.exists(_.names.contains(off))
    def annotation(off: Int) = tree.exists(_.annotations.contains(off))
    if sys.env.contains("DEBUG") then
      for t <- toks do
        val mark = if named(t.offset) then " named" else ""
        println(s"${t.offset} ${t.lastOffset} ${Tokens.showToken(t.token)} ${t.name}$mark")
    def tok(i: Int) = if i >= 0 && i < n then toks(i).token else EOF
    // Where each token ends.
    val ends = new Array[Int](n)
    for i <- 0 until n do
      val t = toks(i)
      ends(i) = t.token match
        case LPAREN | RPAREN | LBRACKET | RBRACKET | LBRACE | RBRACE | COMMA | SEMI | DOT => t.offset + 1
        case IDENTIFIER => t.offset + t.name.nn.length
        case _ =>
          var end = toks(i + 1).lastOffset
          // The scanner takes in a `;` before `else`.
          if toks(i + 1).token == ELSE && end > t.offset && src.charAt(end - 1) == ';' then
            end -= 1
            while end > t.offset && Character.isWhitespace(src.charAt(end - 1)) do end -= 1
          end

    val xml = Recording.xml.toIndexedSeq
    def inXml(off: Int) = xml.exists((s, e) => s <= off && off < e)

    val want = new Array[String](data.length)
    val wantIdents = ArrayBuffer[(Int, Int)]()
    // After an error, a token can seem to end past the text.
    def fill(from: Int, to: Int, kind: String) =
      val (a, z) = (math.min(from, src.length), math.min(to, src.length))
      if a < z then java.util.Arrays.fill(want.asInstanceOf[Array[Object]], byteAt(a), byteAt(z), kind)
    def ident(from: Int, to: Int) =
      if to <= src.length then wantIdents += ((byteAt(from), byteAt(to)))

    // An error on the line of an `end` can make the scanner's lookahead
    // stop early, as at an unclosed string, so that it reads an end
    // marker.
    def endBeforeError(off: Int) =
      firstError < src.length && firstError >= off
      && !src.substring(off, firstError).exists(c => c == '\n' || c == '\r' || c == '\f')

    var prev = 0
    for i <- 0 until n do
      val t = toks(i)
      val start = math.min(t.offset, src.length)
      val end = math.min(ends(i), src.length)
      if start >= prev then gap(src, prev, start, want, byteAt, inXml)
      // Whether the soft word here is a keyword, or None if we can't
      // tell without trees.
      def softKeyword: Option[Boolean] =
        val name = t.name.nn
        if !Soft.contains(name) then Some(false)
        else if tree.isEmpty then if name == "end" && !endBeforeError(start) then Some(false) else None
        else
          softWords += 1
          Some(
            !named(start)
            // The name in an end marker, the name that a context bound
            // gets after `as`, and a name after `$` in a string, have no
            // trees at their offsets.
            && tok(i - 1) != END
            && tok(i - 1) != STRINGPART
            && !(i > 0 && toks(i - 1).token == IDENTIFIER && toks(i - 1).name == "as" && !named(toks(i - 1).offset))
            // The qualifier of `private[p]` has none either.
            && !(i > 1 && tok(i - 1) == LBRACKET && (tok(i - 2) == PRIVATE || tok(i - 2) == PROTECTED)))
      t.token match
        case IDENTIFIER =>
          val name = t.name.nn
          val kind =
            if name == "$" && tok(i + 1) == LBRACE then "Keyword"
            else if !Chars.isIdentifierStart(name.codePointAt(0)) then "Operator"
            else if (migration || src.contains("3.0-migration")) && (name == "enum" || name == "given") then Any
            else softKeyword match
              case Some(true) => "Keyword"
              case Some(false) => "Identifier"
              case None => "Identifier|Keyword"
          fill(start, end, kind)
          if kind == "Identifier" then ident(start, end)
        case BACKQUOTED_IDENT | INTERPOLATIONID =>
          fill(start, end, "Identifier")
          ident(start, end)
        case QUOTEID =>
          fill(start, start + 1, "Keyword")
          val kind = wordKind(t.name.nn)
          fill(start + 1, end, kind)
          if kind == "Identifier" then ident(start + 1, end)
        case CASECLASS | CASEOBJECT =>
          fill(start, start + 4, "Keyword")
          val word = if t.token == CASECLASS then 5 else 6
          gap(src, start + 4, end - word, want, byteAt, inXml)
          fill(end - word, end, "Keyword")
        case STRINGPART =>
          fill(start, end, "String")
          // The `$` before a name or a block.
          fill(end - 1, end, "Punctuation")
        case AT if tree.isEmpty => fill(start, end, "Attribute|Operator")
        case AT if !annotation(start) => fill(start, end, "Operator")
        case AT => fill(start, end, "Attribute")
        case XMLSTART => fill(start, end, Any)
        case END if endBeforeError(start) => fill(start, end, "Identifier|Keyword")
        case _ => fill(start, end, kind(t.token))
      prev = math.max(prev, end)
    gap(src, prev, src.length, want, byteAt, inXml)
    // scala-cli and Ammonite leave out a `#!` line at the start.
    if src.startsWith("#!") then
      val nl = src.indexWhere(c => c == '\n' || c == '\r') match
        case -1 => src.length
        case i => i
      fill(0, nl, "Comment")
      wantIdents.filterInPlace(_._1 >= byteAt(nl))

    // The name of an annotation, as in `@a.b.C`, gets the attribute color.
    for i <- 0 until n if toks(i).token == AT && (tree.isEmpty || annotation(toks(i).offset)) do
      val kind = if tree.isEmpty then "Attribute|Identifier" else "Attribute"
      var j = i + 1
      def name(j: Int) =
        (tok(j) == IDENTIFIER && Chars.isIdentifierStart(toks(j).name.nn.codePointAt(0))) || tok(j) == BACKQUOTED_IDENT
      def mark(j: Int) =
        fill(toks(j).offset, ends(j), kind)
        wantIdents.filterInPlace(_._1 != byteAt(math.min(toks(j).offset, src.length)))
      if name(j) then
        mark(j)
        while tok(j + 1) == DOT && name(j + 2) do
          mark(j + 1)
          mark(j + 2)
          j += 2

    val got = new Array[String](data.length)
    val gotIdents = ArrayBuffer[(Int, Int)]()
    for line <- tokFile.split("\n") if line.nonEmpty do
      val f = line.split(" ")
      val (a, z) = (f(0).toInt, f(1).toInt)
      java.util.Arrays.fill(got.asInstanceOf[Array[Object]], a, z, f(2))
      if f(2) == "Identifier" then gotIdents += ((a, z))

    // The tests of capture checking turn it on with options rather than
    // imports, in directories called `captures`.
    def excuse: Option[String] =
      if src.contains("experimental.captureChecking") || src.contains("experimental.separationChecking")
         || file.contains("/captures/") || src.contains("caps.") then
        Some("capture checking, which changes the syntax")
      else if src.contains("experimental.dedentedStringLiterals") then
        Some("dedented strings, which an experimental feature adds")
      else if src.contains("experimental.magic") then
        Some("the experimental `magic` feature, which adds `spec` strings")
      else None

    val end = byteAt(limit)
    var i = 0
    while i < end do
      if !agrees(want(i), got(i)) then
        excuse match
          case Some(why) => known(why) = known.getOrElse(why, 0) + 1
          case None => note(s"scala=${want(i)} tergi=${got(i)}", s"$file:${context(data, i)}")
        return excuse.isDefined
      i += 1

    // Identifiers whose bytes could have other colors don't count.
    def sure(r: (Int, Int)) = r._2 <= end && (r._1 until r._2).forall(k => want(k) == "Identifier")
    val wanted = wantIdents.filter(sure).sorted
    val gotten = gotIdents.filter(sure)
    i = 0
    while i < math.max(wanted.size, gotten.size) do
      val w = wanted.lift(i)
      val g = gotten.lift(i)
      if w != g then
        val first = (w ++ g).map(_._1).min
        excuse match
          case Some(why) => known(why) = known.getOrElse(why, 0) + 1
          case None => note("identifiers start or end in different places", s"$file:${context(data, first)}")
        return excuse.isDefined
      i += 1
    true

  /** The color of a token that isn't an identifier or a special case. */
  def kind(token: Int): String = token match
    case TRUE | FALSE | NULL => "Constant"
    case INTLIT | DECILIT | EXPOLIT | LONGLIT | FLOATLIT | DOUBLELIT => "Number"
    case CHARLIT | STRINGLIT => "String"
    case LPAREN | RPAREN | LBRACE | RBRACE | LBRACKET | RBRACKET | SEMI | COMMA | DOT => "Punctuation"
    case COLONop | COLONfollow | COLONeol => "Punctuation"
    case USCORE | QUOTE => "Keyword"
    case EQUALS | ARROW | LARROW | SUBTYPE | SUPERTYPE | HASH | VIEWBOUND | TLARROW | CTXARROW => "Operator"
    case ERROR => "an error"
    case t if Tokens.alphaKeywords.contains(t) => "Keyword"
    case t => s"token ${Tokens.showToken(t)}"

  /** Mark the comments and stray text between two tokens. A `,` or a `;`
   *  that the scanner left out, before `)` or `else`, is punctuation. */
  def gap(src: String, from: Int, to: Int, want: Array[String], byteAt: Array[Int], inXml: Int => Boolean): Unit =
    var i = from
    while i < to do
      var end = i + 1
      var kind: String | Null = null
      if inXml(i) then kind = Any
      else if src.startsWith("//", i) then
        while end < to && !"\n\r\u001a".contains(src.charAt(end)) do end += 1
        kind = "Comment"
      else if src.startsWith("/*", i) then
        var depth = 1
        end = i + 2
        while end < to && depth > 0 do
          if src.startsWith("/*", end) then { depth += 1; end += 2 }
          else if src.startsWith("*/", end) then { depth -= 1; end += 2 }
          else end += 1
        end = math.min(end, to)
        kind = "Comment"
      else
        val c = src.charAt(i)
        if c == ',' || c == ';' then kind = "Punctuation"
        else if !(c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\f' || c == '\u001a') then kind = Stray
      if kind != null then java.util.Arrays.fill(want.asInstanceOf[Array[Object]], byteAt(i), byteAt(end), kind)
      i = end

  /** The line of a byte, with ⟦ where the difference starts. */
  def context(data: Array[Byte], at: Int): String =
    var start = at
    var end = at
    while start > 0 && data(start - 1) != '\n' do start -= 1
    while end < data.length && data(end) != '\n' do end += 1
    val line = 1 + (0 until start).count(data(_) == '\n')
    var before = new String(data, start, at - start, StandardCharsets.UTF_8)
    var after = new String(data, at, end - at, StandardCharsets.UTF_8)
    if before.length > 60 then before = before.substring(before.length - 60)
    if after.length > 40 then after = after.substring(0, 40)
    s"$line: $before⟦$after"

  /** Pieces of Scala, and of things that look like it, for random texts. */
  val Pieces = Vector(
    "x", "foo", "Bar", "_", "_x", "x_", "foo_+", "a_b_=", "$", "$x", "`a b`", "`", "end", "using",
    "inline", "as", "derives", "extension", "open", "if", "then", "case", "class", "object", "val",
    "def", "this", "true", "null", "given", " ", " ", " ", "  ", "\t", "\n", "\n", "\r\n", "\r",
    "\f", "0", "1", "42", "0x1F", "0X", "0b101", "0b2", "1L", "1l", "1.5", "1.", ".5", "1e5",
    "1E-3", "1e", "1e+", "1.5f", "2D", "1_000", "1_", "08", "1.0e_1", "\"", "\"a\"", "\"\"",
    "\"\"\"", "\"\"\"\"", "\\", "\\n", "\\t", "\\u0041", "\\uuU00e9", "\\u12", "\\q", "\\0",
    "\\377", "\\\"", "\\\\", "\\$", "s\"", "f\"", "raw\"", "s\"\"\"", "id\"\"", "${", "}", "$$",
    "$\"", "$_", "{", "(", ")", "[", "]", ",", ";", ".", "..", "'", "'a'", "'\\n'", "'\\''",
    "'ab", "''", "'''", "''''", "'{", "'[", "' '", "'+", "'+'", "'\\", "//", "/*", "*/", "/",
    "*", "+", "-", ":", "::", "=", "==", "=>", "<-", "<:", ">:", "@", "@@", "#", "<", "< ",
    "<a", "<a/>", "</a>", ">", "<=", "?", "!", "|", "&", "^", "~", "%", "\u2264", "\u2192",
    "\u21D2", "\u2190", "\u00E9", "\u4E2D", "\uD83D\uDE00", "\uD801\uDC00", "\u0000", "\u0001",
    "\u00A0", "\u00B7", "\u0301", "\u200B")

  /** Write random texts made of pieces to <dir>/<n>.scala. */
  def generate(dir: Path, cases: Int, seed: Long): Unit =
    Files.createDirectories(dir)
    val random = Random(seed)
    for n <- 0 until cases do
      val text = StringBuilder()
      for _ <- 0 until random.nextInt(40) do
        text ++= Pieces(random.nextInt(Pieces.size))
      Files.writeString(dir.resolve(s"$n.scala"), text.toString)
