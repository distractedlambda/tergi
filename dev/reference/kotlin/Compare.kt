// Checks tergi's Kotlin tokens against the lexer and parser of the Kotlin
// compiler.
//
// Usage: compare <work>
//        generate <dir> <cases> <seed>
//
// `compare` reads each file in <work>/files.txt with the compiler's lexer,
// KotlinLexer, and parses it with KotlinLightParser, the parser that the
// compiler uses to build its light tree. From those it works out the color
// that each byte should get, and compares it with the color that tergi
// gave the byte in <work>/tokens. It also checks that each identifier
// starts and ends in the same place, since identifiers get their colors
// from their names.
//
// Soft keywords, such as `data`, `get` and `by`, are names to the lexer.
// The parser turns a name into a keyword where it reads it as one, and the
// leaves of its tree have those types, so a word must be a keyword in
// tergi's tokens exactly where its leaf is a keyword.
//
// The compiler's tests hold many files with errors on purpose, and random
// texts are full of them. For those, the parser's choices aren't checked,
// only what the lexer decides: comments, strings, escapes, numbers and
// where names start and end.
//
// `generate` writes random texts made of pieces of Kotlin.

// Setting up the compiler's environment is an internal API.
@file:OptIn(CompilerConfiguration.Internals::class, CoreEnvironmentDeprecation::class)

import com.intellij.lang.LighterASTNode
import com.intellij.openapi.util.Disposer
import com.intellij.openapi.util.Ref
import com.intellij.psi.TokenType
import com.intellij.psi.tree.IElementType
import java.io.File
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction
import java.nio.charset.StandardCharsets
import kotlin.random.Random
import kotlin.system.exitProcess
import org.jetbrains.kotlin.CoreEnvironmentDeprecation
import org.jetbrains.kotlin.KtInMemoryTextSourceFile
import org.jetbrains.kotlin.KtNodeTypes
import org.jetbrains.kotlin.cli.jvm.compiler.KotlinCoreEnvironment
import org.jetbrains.kotlin.config.CompilerConfiguration
import org.jetbrains.kotlin.lexer.KotlinLexer
import org.jetbrains.kotlin.lexer.KtKeywordToken
import org.jetbrains.kotlin.lexer.KtTokens
import org.jetbrains.kotlin.parsing.KotlinLightParser

val EXAMPLES = System.getenv("EXAMPLES")?.toInt() ?: 8

val differences = LinkedHashMap<String, MutableList<String>>()
var compared = 0
var differing = 0
var rejected = 0
var notUtf8 = 0
var crashed = 0
var softWords = 0

fun note(key: String, example: String) {
    differences.getOrPut(key) { mutableListOf() }.add(example)
}

fun main(args: Array<String>) {
    // Deeply nested code in the compiler's tests needs a deep stack, in
    // the parser and in walking its tree.
    var status = 1
    val t = Thread(null, {
        status = when (args.getOrNull(0)) {
            "compare" -> compare(File(args[1]))
            "generate" -> {
                generate(File(args[1]), args[2].toInt(), args[3].toLong())
                0
            }
            else -> {
                System.err.println("usage: compare <work> | generate <dir> <cases> <seed>")
                2
            }
        }
    }, "main", 1L shl 30)
    t.start()
    t.join()
    exitProcess(status)
}

// ---------------------------------------------------------------------
// Random texts
// ---------------------------------------------------------------------

val PIECES = listOf(
    " ", " ", "\n", "\n", "\t", "\r\n", "\r", "\u000c", "\u000b", "\u00a0", "\u2028", "\ufeff",
    "a", "b1", "_", "x_y", "\u00e9", "\u65e5\u672c", "e\u0301", "\u0661", "\u2160", "`a b`", "`", "``", "`a\nb`",
    "$", "$$", "$$$", "{", "}", "(", ")", "[", "]", "\"", "\"\"\"", "\"\"\"\"", "'", "'a'", "'\\''",
    "\\", "\\n", "\\t", "\\$", "\\\"", "\\u0041", "\\u12", "\\q", "\\\n",
    "/*", "*/", "/**", "/**/", "//", "#!", "#", "@", ":", "::", ";", ";;", ",", ".", "..", "..<", "...",
    "?", "?.", "?:", "!", "!!", "!in", "!is", "!inx", "in", "is", "as", "as?", "asx",
    "0", "1", "09", "0x1F", "0X", "0b10", "0B2", "1_000", "1__", "1L", "1uL", "1Lu", "1u", "1.5", ".5", "1.", "1..2",
    "1e5", "1e", "1E+", "1e-3f", "1f", "1F", "1d", "1.5F", "0x1.5", "1.e2",
    "=", "==", "===", "!=", "!==", "->", "=>", "+", "++", "+=", "-", "--", "-=", "*", "*=", "/", "/=", "%", "%=",
    "<", ">", "<=", ">=", "&&", "&", "||", "|", "^", "~",
    "this", "true", "false", "null", "val", "var", "fun", "class", "object", "typealias", "typeof",
    "data", "get", "set", "by", "where", "out", "suspend", "dynamic", "field", "file", "import",
    "\${", "\$a", "\$`b`", "\$this", "\$thisx", "\${'\$'}", "\$\$\"", "\$\"", "\$\$a", "\$\${",
)

fun generate(dir: File, cases: Int, seed: Long) {
    dir.mkdirs()
    val random = Random(seed)
    for (n in 0 until cases) {
        val sb = StringBuilder()
        repeat(1 + random.nextInt(40)) { sb.append(PIECES[random.nextInt(PIECES.size)]) }
        File(dir, "$n.kt").writeText(sb.toString())
    }
}

// ---------------------------------------------------------------------
// Comparing
// ---------------------------------------------------------------------

fun compare(work: File): Int {
    val disposable = Disposer.newDisposable()
    // This sets up the application that the parser needs, as the
    // compiler's command line does.
    System.setProperty("idea.home.path", System.getProperty("java.io.tmpdir"))
    System.setProperty("idea.ignore.disabled.plugins", "true")
    KotlinCoreEnvironment.getOrCreateApplicationEnvironmentForProduction(disposable, CompilerConfiguration())

    val paths = work.resolve("files.txt").readLines().filter { it.isNotEmpty() }.map { line ->
        val tab = line.indexOf('\t')
        if (tab < 0) line else line.substring(tab + 1)
    }
    val decoder = StandardCharsets.UTF_8.newDecoder()
        .onMalformedInput(CodingErrorAction.REPORT)
        .onUnmappableCharacter(CodingErrorAction.REPORT)
    for ((n, path) in paths.withIndex()) {
        val bytes = File(path).readBytes()
        val text = try {
            decoder.decode(ByteBuffer.wrap(bytes)).toString()
        } catch (e: CharacterCodingException) {
            notUtf8++
            continue
        }
        val rel = path.removePrefix(work.absolutePath + "/")
        val tok = work.resolve("tokens/$n.tok")
        if (!tok.exists()) {
            differing++
            println("$rel: tergi wrote no tokens for it")
            continue
        }
        try {
            if (!check(rel, path, text, bytes, tok.readText())) differing++
        } catch (e: Throwable) {
            if (e is StackOverflowError || e is OutOfMemoryError) {
                crashed++
            } else {
                throw RuntimeException("checking $rel", e)
            }
        }
    }

    println("A soft keyword is a Keyword where the parser reads it as one, and an Identifier elsewhere.")
    differences.entries.sortedByDescending { it.value.size }.forEach { (key, examples) ->
        println("${examples.size} times: $key")
        examples.take(EXAMPLES).forEach { println("    $it") }
    }
    println(
        "${paths.size} files: $compared parsed and compared, $differing differ, " +
            "$rejected with errors (only lexed), $notUtf8 not UTF-8, $crashed too deep for the compiler; " +
            "$softWords soft keywords checked"
    )
    return if (differing > 0) 1 else 0
}

val COMMENTS = setOf(KtTokens.EOL_COMMENT, KtTokens.BLOCK_COMMENT, KtTokens.DOC_COMMENT, KtTokens.SHEBANG_COMMENT)
val PUNCTUATION = setOf(
    KtTokens.LPAR, KtTokens.RPAR, KtTokens.LBRACE, KtTokens.RBRACE, KtTokens.LBRACKET, KtTokens.RBRACKET,
    KtTokens.COMMA, KtTokens.SEMICOLON, KtTokens.DOUBLE_SEMICOLON, KtTokens.COLON, KtTokens.COLONCOLON, KtTokens.DOT,
)
val STRING_PARTS = setOf(
    KtTokens.OPEN_QUOTE, KtTokens.CLOSING_QUOTE, KtTokens.REGULAR_STRING_PART, KtTokens.INTERPOLATION_PREFIX,
)
val TEMPLATE = setOf(
    KtTokens.SHORT_TEMPLATE_ENTRY_START, KtTokens.LONG_TEMPLATE_ENTRY_START, KtTokens.LONG_TEMPLATE_ENTRY_END,
)
val SOFT_TEXTS = KtTokens.SOFT_KEYWORDS.types.map { (it as KtKeywordToken).value }.toSet()

/** Whether an escape is one that Kotlin accepts. */
fun validEscape(s: String): Boolean = when {
    s.length == 2 -> s[1] in "tbnr'\"\\$"
    s.length == 6 && s[1] == 'u' -> s.substring(2).all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' }
    else -> false
}

/** The kinds of the characters of a character literal, from `from`. */
fun charLiteral(text: String, from: Int, to: Int, kinds: Array<String?>) {
    var i = from + 1
    for (j in from until to) kinds[j] = "String"
    while (i < to) {
        if (text[i] == '\\' && i + 1 < to) {
            val len = if (text[i + 1] == 'u' && i + 6 <= to &&
                text.substring(i + 2, i + 6).all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' }
            ) 6 else 1 + Character.charCount(text.codePointAt(i + 1))
            if (validEscape(text.substring(i, i + len))) for (j in i until i + len) kinds[j] = "Escape"
            i += len
        } else {
            i++
        }
    }
}

class Leaf(val start: Int, val end: Int, val type: IElementType)

fun check(rel: String, path: String, original: String, bytes: ByteArray, tokFile: String): Boolean {
    // The compiler reads `\r\n` and `\r` as line breaks, and so does tergi.
    val text = original.replace('\r', '\n')

    // The byte offset of each char offset.
    val byteAt = IntArray(text.length + 1)
    run {
        var b = 0
        for (i in 0..text.length) {
            byteAt[i] = b
            if (i < text.length) {
                val c = text[i]
                b += if (c.code < 0x80) 1 else if (c.code < 0x800) 2 else if (Character.isSurrogate(c)) 2 else 3
            }
        }
    }

    // The lexer's tokens.
    val raw = ArrayList<Leaf>()
    val lexer = KotlinLexer()
    lexer.start(text)
    while (lexer.tokenType != null) {
        raw.add(Leaf(lexer.tokenStart, lexer.tokenEnd, lexer.tokenType!!))
        lexer.advance()
    }

    // The parser's leaves, and what's part of annotations and labels.
    val errors = ArrayList<String>()
    val tree = KotlinLightParser.buildLightTree(
        text,
        KtInMemoryTextSourceFile(File(path).name, path, text),
    ) { start, _, message -> errors.add("$start: $message") }
    val leafType = HashMap<Int, Leaf>()
    val attribute = HashSet<Int>()
    val label = HashSet<Int>()
    fun walk(node: LighterASTNode, attr: Boolean, inLabel: Boolean) {
        val ref = Ref<Array<LighterASTNode?>>()
        val count = tree.getChildren(node, ref)
        if (count == 0) {
            if (node.endOffset > node.startOffset) {
                leafType[node.startOffset] = Leaf(node.startOffset, node.endOffset, node.tokenType)
                if (attr && (node.tokenType == KtTokens.IDENTIFIER || node.tokenType == KtTokens.DOT)) {
                    attribute.add(node.startOffset)
                }
                if (inLabel) label.add(node.startOffset)
            }
            return
        }
        val children = ref.get().take(count).filterNotNull()
        val type = node.tokenType
        val annotation = type == KtNodeTypes.ANNOTATION_ENTRY || type == KtNodeTypes.ANNOTATION
        for (child in children) {
            val ct = child.tokenType
            when {
                annotation && (ct == KtTokens.AT || ct == KtTokens.COLON) -> {
                    attribute.add(child.startOffset)
                    walk(child, false, inLabel)
                }
                annotation && ct == KtNodeTypes.ANNOTATION_TARGET -> {
                    attribute.add(child.startOffset)
                    walk(child, false, inLabel)
                }
                type == KtNodeTypes.ANNOTATION_ENTRY && ct == KtNodeTypes.CONSTRUCTOR_CALLEE -> walk(child, true, inLabel)
                ct == KtNodeTypes.TYPE_ARGUMENT_LIST -> walk(child, false, inLabel)
                ct == KtNodeTypes.LABEL -> walk(child, false, true)
                else -> walk(child, attr, inLabel)
            }
        }
    }
    walk(tree.root, false, false)
    val parsed = errors.isEmpty()
    if (parsed) compared++ else rejected++

    // The kind of each char.
    val kinds = arrayOfNulls<String>(text.length)
    val words = ArrayList<IntArray>()
    val identifiers = ArrayList<IntArray>()
    var i = 0
    while (i < raw.size) {
        val t = raw[i]
        val leaf = leafType[t.start]
        var end = t.end
        val type = if (leaf != null && leaf.end >= t.end) leaf.type else t.type
        if (leaf != null && leaf.end > t.end) {
            // A token the parser joined, such as `?.`.
            while (i + 1 < raw.size && raw[i + 1].start < leaf.end) i++
            end = leaf.end
        }
        if (t.type == KtTokens.IDENTIFIER || t.type == KtTokens.FIELD_IDENTIFIER) {
            words.add(intArrayOf(byteAt[t.start], byteAt[t.end]))
            if (text.substring(t.start, t.end) in SOFT_TEXTS) softWords++
        }
        val kind: String? = when {
            t.type in COMMENTS -> "Comment"
            type == TokenType.WHITE_SPACE || type == KtTokens.DANGLING_NEWLINE -> null
            type == TokenType.BAD_CHARACTER -> null
            t.start in attribute -> "Attribute"
            t.start in label -> "Lifetime"
            type == KtTokens.IDENTIFIER || type == KtTokens.FIELD_IDENTIFIER -> "Identifier"
            type == KtTokens.TRUE_KEYWORD || type == KtTokens.FALSE_KEYWORD || type == KtTokens.NULL_KEYWORD -> "Constant"
            type is KtKeywordToken -> "Keyword"
            type == KtTokens.INTEGER_LITERAL || type == KtTokens.FLOAT_LITERAL -> "Number"
            type == KtTokens.CHARACTER_LITERAL -> {
                charLiteral(text, t.start, t.end, kinds)
                i++
                continue
            }
            type in STRING_PARTS -> "String"
            type == KtTokens.ESCAPE_SEQUENCE -> if (validEscape(text.substring(t.start, t.end))) "Escape" else "String"
            type in TEMPLATE -> "Punctuation"
            type in PUNCTUATION -> "Punctuation"
            else -> "Operator"
        }
        if (kind == "Identifier") identifiers.add(intArrayOf(byteAt[t.start], byteAt[end]))
        for (j in t.start until end) kinds[j] = kind
        i++
    }

    val want = arrayOfNulls<String>(bytes.size)
    for (j in text.indices) {
        val k = kinds[j] ?: continue
        for (b in byteAt[j] until byteAt[j + 1]) want[b] = k
    }

    val got = arrayOfNulls<String>(bytes.size)
    val gotIdents = ArrayList<IntArray>()
    for (line in tokFile.split('\n')) {
        if (line.isEmpty()) continue
        val f = line.split(' ')
        val a = f[0].toInt()
        val b = f[1].toInt()
        for (j in a until b) got[j] = f[2]
        if (f[2] == "Identifier") gotIdents.add(intArrayOf(a, b))
    }

    if (parsed) {
        for (j in bytes.indices) {
            if (want[j] != got[j]) {
                note("compiler=${want[j]} tergi=${got[j]}", "$rel:${context(bytes, j)}")
                return false
            }
        }
        for (j in 0 until maxOf(identifiers.size, gotIdents.size)) {
            val w = identifiers.getOrNull(j)
            val g = gotIdents.getOrNull(j)
            if (w == null || g == null || w[0] != g[0] || w[1] != g[1]) {
                val first = listOfNotNull(w?.get(0), g?.get(0)).min()
                note("identifiers start or end in different places", "$rel:${context(bytes, first)}")
                return false
            }
        }
        return true
    }

    // Only what the lexer decides.
    for (j in bytes.indices) {
        val w = coarse(want[j])
        val g = coarse(got[j])
        if (w != g) {
            note("(lexing only) compiler=$w tergi=$g", "$rel:${context(bytes, j)}")
            return false
        }
    }
    val wordSet = words.map { it[0] to it[1] }.toSet()
    for (g in gotIdents) {
        if (g[0] to g[1] !in wordSet) {
            note("(lexing only) an identifier that isn't one of the lexer's names", "$rel:${context(bytes, g[0])}")
            return false
        }
    }
    return true
}

/** The kinds that only the lexer decides, as far as it does. */
fun coarse(kind: String?): String? = when (kind) {
    // The parser reads `$null` in a string as the keyword, to report it.
    "Identifier", "Keyword", "Constant", "Attribute", "Lifetime", "Operator", "Punctuation" -> "Code"
    else -> kind
}

/** The line of a byte, with ⟦ where the difference starts. */
fun context(data: ByteArray, at: Int): String {
    var start = at
    var end = at
    var line = 1
    while (start > 0 && data[start - 1] != '\n'.code.toByte()) start--
    while (end < data.size && data[end] != '\n'.code.toByte()) end++
    for (j in 0 until start) if (data[j] == '\n'.code.toByte()) line++
    var before = String(data, start, at - start, StandardCharsets.UTF_8)
    var after = String(data, at, end - at, StandardCharsets.UTF_8)
    if (before.length > 60) before = before.substring(before.length - 60)
    if (after.length > 40) after = after.substring(0, 40)
    return "$line: $before⟦$after"
}
