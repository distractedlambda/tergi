// Checks tergi's Groovy tokens against the lexer and parser of Groovy.
// Usage: Compare <work>
//
// Groovy's AstBuilder parses each file in <work>/files.txt the way the
// compiler does, and we keep its tokens and its parse tree. From those we
// work out the color that each byte should get, and compare it with the
// color that tergi gave the byte in <work>/tokens. Comments are the
// tokens that the lexer reads as comments, and the `#!` lines that it
// skips.
// Escapes count as strings, since Groovy doesn't mark them. We also check
// that each identifier starts and ends in the same place, since
// identifiers get their colors from their names.
//
// The parser takes some of Groovy's keywords as names, in its
// `identifier` rule, and takes any of them as the name of a member, as
// in `a.class`, or as the key of a map, as in `[in: 1]`, in its
// `keywords` rule. Those are identifiers where the tree has them in one
// of those rules, and keywords everywhere else.
//
// Files that Groovy's parser rejects are only counted, since its tests
// hold files with errors on purpose.
//
// `Compare generate <work>` writes random texts for the check, which
// `prepare` runs. The parser rejects nearly all of them, so only Groovy's
// lexer reads them, and each keyword can be a keyword or a name. Texts
// that the lexer rejects are counted too.

import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.nio.ByteBuffer;
import java.nio.charset.CharacterCodingException;
import java.nio.charset.CodingErrorAction;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Random;
import java.util.Set;

import groovyjarjarantlr4.v4.runtime.CharStream;
import groovyjarjarantlr4.v4.runtime.CharStreams;
import groovyjarjarantlr4.v4.runtime.CommonToken;
import groovyjarjarantlr4.v4.runtime.CommonTokenStream;
import groovyjarjarantlr4.v4.runtime.ParserRuleContext;
import groovyjarjarantlr4.v4.runtime.Token;
import groovyjarjarantlr4.v4.runtime.tree.ParseTree;
import groovyjarjarantlr4.v4.runtime.tree.TerminalNode;
import org.apache.groovy.parser.antlr4.AstBuilder;
import org.apache.groovy.parser.antlr4.GroovyLangLexer;
import org.apache.groovy.parser.antlr4.GroovyLangParser;
import org.apache.groovy.parser.antlr4.GroovyLexer;
import org.apache.groovy.parser.antlr4.GroovyParser;
import org.codehaus.groovy.control.CompilerConfiguration;
import org.codehaus.groovy.control.ErrorCollector;
import org.codehaus.groovy.control.SourceUnit;

public class Compare {
    static final int EXAMPLES = Integer.parseInt(System.getenv().getOrDefault("EXAMPLES", "8"));

    // The keywords that the parser's `identifier` rule takes as names.
    static final Set<Integer> CONTEXTUAL = Set.of(
        GroovyLexer.AS, GroovyLexer.ASYNC, GroovyLexer.AWAIT, GroovyLexer.DEFER, GroovyLexer.IN,
        GroovyLexer.MODULE, GroovyLexer.PERMITS, GroovyLexer.RECORD, GroovyLexer.SEALED,
        GroovyLexer.TRAIT, GroovyLexer.VAL, GroovyLexer.VAR, GroovyLexer.YIELD);

    // A color that tergi never gives, for text between tokens that is
    // neither white space nor a comment.
    static final String STRAY = "stray text";

    // Files with differences that we know about, and why.
    static final Map<String, String> KNOWN = Map.of();

    static final Map<String, List<String>> differences = new LinkedHashMap<>();
    static final Map<String, Integer> known = new LinkedHashMap<>();
    static int compared, differing, rejected, notUtf8, words, randomTexts, randomRejected;

    static Method buildCST;
    static Field parserField;

    static final String BACKSLASH = "\\";

    // The pieces that random texts are made of.
    static final String[] PIECES = {
        "a", "b1", "$x", "_", "Foo", "it", "def", "in", "as", "var", "val", "class", "this",
        "null", "true", "new", "record", "yield", "return", "if", "switch", "case", "default",
        "import", "static", "trait", "async", "await", "non-sealed", "@", "@A", "@interface",
        "0", "1", "0x1F", "1.5", ".5", "1e5", "1G", "2i", "1_", "0b1", "09", "1L", "0x1p3",
        " ", " ", " ", " ", "\n", "\n", "\t", "\r\n", BACKSLASH + "\n",
        "\"", "\"", "'", "'", "\"\"\"", "'''", "/", "/", "/", "$/", "/$", "$", "${", "$$",
        BACKSLASH, BACKSLASH + "/", BACKSLASH + "n", BACKSLASH + "$", BACKSLASH + "u0041",
        BACKSLASH + "'", BACKSLASH + "\"", "//", "/*", "*/", "#!",
        "(", ")", "[", "]", "{", "}", "?[", ";", ",", ".", "..", "..<", "<..<", "...", "?.",
        "*.", "??.", ".&", ".@", "::", ":", "?", "?:", "=", "==", "===", "!", "!in ",
        "!instanceof ", "+", "-", "*", "**", "++", "--", "<", ">", ">>=", "->", "=~", "==~",
        "<=>", "&", "|", "%", "~", "é", "ß", "x.y",
    };

    static void generate(Path work) throws Exception {
        int cases = Integer.parseInt(System.getenv().getOrDefault("CASES", "5000"));
        long seed = Long.parseLong(System.getenv().getOrDefault("SEED", "1"));
        Random random = new Random(seed);
        Path dir = work.resolve("random");
        Files.createDirectories(dir);
        StringBuilder list = new StringBuilder();
        for (int i = 0; i < cases; i++) {
            StringBuilder text = new StringBuilder();
            for (int n = 1 + random.nextInt(40); n > 0; n--) {
                text.append(PIECES[random.nextInt(PIECES.length)]);
            }
            Path p = dir.resolve(i + ".groovy");
            Files.writeString(p, text);
            list.append("Groovy\t").append(p).append('\n');
        }
        Files.writeString(work.resolve("files.txt"), list, StandardOpenOption.APPEND);
        System.out.println(cases + " random texts with seed " + seed);
    }

    public static void main(String[] args) throws Exception {
        if (args[0].equals("generate")) {
            generate(Path.of(args[1]));
            return;
        }
        Path work = Path.of(args[0]);
        buildCST = AstBuilder.class.getDeclaredMethod("buildCST");
        buildCST.setAccessible(true);
        parserField = AstBuilder.class.getDeclaredField("parser");
        parserField.setAccessible(true);

        List<String> lines = Files.readAllLines(work.resolve("files.txt"));
        var decoder = StandardCharsets.UTF_8.newDecoder()
            .onMalformedInput(CodingErrorAction.REPORT)
            .onUnmappableCharacter(CodingErrorAction.REPORT);
        for (int n = 0; n < lines.size(); n++) {
            String line = lines.get(n);
            if (line.isEmpty()) continue;
            int tab = line.indexOf('\t');
            Path path = Path.of(tab < 0 ? line : line.substring(tab + 1));
            byte[] bytes = Files.readAllBytes(path);
            // tergi only lexes UTF-8, so there's nothing to compare.
            try {
                decoder.decode(ByteBuffer.wrap(bytes));
            } catch (CharacterCodingException e) {
                notUtf8++;
                continue;
            }
            String rel = work.toAbsolutePath().relativize(path.toAbsolutePath()).toString();
            Path tok = work.resolve("tokens").resolve(n + ".tok");
            if (!Files.exists(tok)) {
                differing++;
                System.out.println(rel + ": tergi wrote no tokens for it");
                continue;
            }
            if (rel.startsWith("random/")) {
                random(rel, bytes, Files.readString(tok));
            } else {
                file(rel, bytes, Files.readString(tok));
            }
        }

        System.out.println("A keyword that Groovy's parser reads as a name is an Identifier.");
        differences.entrySet().stream()
            .sorted((a, b) -> b.getValue().size() - a.getValue().size())
            .forEach(e -> {
                System.out.println(e.getValue().size() + " times: " + e.getKey());
                e.getValue().stream().limit(EXAMPLES).forEach(x -> System.out.println("    " + x));
            });
        known.forEach((why, k) -> System.out.println("known difference in " + k + " files: " + why));
        System.out.printf(
            "%d files: %d compared, %d differ, %d rejected by Groovy, %d not UTF-8; %d keywords checked%n",
            lines.size(), compared, differing, rejected, notUtf8, words);
        if (randomTexts > 0) {
            System.out.printf("of those, %d random texts: %d rejected by Groovy's lexer%n",
                randomTexts, randomRejected);
        }
        System.exit(differing > 0 ? 1 : 0);
    }

    static void note(String key, String example) {
        differences.computeIfAbsent(key, k -> new ArrayList<>()).add(example);
    }

    static void file(String rel, byte[] bytes, String tokFile) throws Exception {
        String text = new String(bytes, StandardCharsets.UTF_8);
        CompilerConfiguration config = new CompilerConfiguration();
        SourceUnit unit = new SourceUnit(rel, text, config, null, new ErrorCollector(config));
        AstBuilder builder = new AstBuilder(unit, false, false);
        ParseTree tree;
        try {
            tree = (ParseTree) buildCST.invoke(builder);
        } catch (InvocationTargetException e) {
            rejected++;
            return;
        }
        GroovyLangParser parser = (GroovyLangParser) parserField.get(builder);
        CommonTokenStream stream = (CommonTokenStream) parser.getInputStream();
        CharStream chars = stream.getTokenSource().getInputStream();
        Map<Integer, String> kinds = new HashMap<>();
        visit(tree, kinds);
        compared++;
        if (!check(rel, text, bytes, kinds, stream.getTokens(), chars, tokFile)) {
            differing++;
        }
    }

    /** Compare a random text with the tokens of Groovy's lexer alone. */
    static void random(String rel, byte[] bytes, String tokFile) {
        String text = new String(bytes, StandardCharsets.UTF_8);
        randomTexts++;
        GroovyLangLexer lexer = new GroovyLangLexer(CharStreams.fromString(text));
        lexer.removeErrorListeners();
        List<? extends Token> all;
        try {
            all = lexer.getAllTokens();
        } catch (Throwable e) {
            all = null;
        }
        // The lexer drops what's left of a string that doesn't end, and
        // leaves the error to the parser.
        boolean inString = lexer._mode != GroovyLexer.DEFAULT_MODE;
        for (int m : lexer._modeStack.toArray()) inString |= m != GroovyLexer.DEFAULT_MODE;
        if (all == null || inString) {
            rejected++;
            randomRejected++;
            return;
        }
        // getAllTokens doesn't number the tokens.
        List<Token> toks = new ArrayList<>();
        Map<Integer, String> kinds = new HashMap<>();
        int counted = words;
        for (int i = 0; i < all.size(); i++) {
            CommonToken t = new CommonToken(all.get(i));
            t.setTokenIndex(i);
            toks.add(t);
            // Without the parser, a keyword can be a name, a name can be
            // part of an annotation, and so on.
            String kind = switch (kind(t, null)) {
                case "Keyword" -> "Keyword|Identifier|Attribute";
                case "Constant" -> "Constant|Identifier";
                case "Identifier" -> "Identifier|Attribute";
                case "Attribute" -> "Attribute|Operator|Keyword";
                case "Punctuation" -> t.getType() == GroovyLexer.DOT ? "Punctuation|Attribute" : "Punctuation";
                default -> kind(t, null);
            };
            kinds.put(i, kind);
        }
        words = counted;
        compared++;
        if (!check(rel, text, bytes, kinds, toks, lexer.getInputStream(), tokFile)) {
            differing++;
        }
    }

    /** Whether tergi's tokens agree with Groovy's on one file. */
    static boolean check(String file, String text, byte[] data, Map<Integer, String> kinds,
                         List<Token> toks, CharStream chars, String tokFile) {
        // The byte offset of each index in the lexer's input, which counts
        // code points, or UTF-16 units in older versions of ANTLR.
        boolean codePoints = chars.size() != text.length();
        int n = codePoints ? text.codePointCount(0, text.length()) : text.length();
        int[] units = codePoints ? text.codePoints().toArray() : text.chars().toArray();
        int[] byteAt = new int[n + 1];
        for (int i = 0, b = 0, c = 0; i <= n; i++) {
            byteAt[i] = b;
            if (i < n) {
                int cp = codePoints ? text.codePointAt(c) : text.charAt(c);
                int width = codePoints ? Character.charCount(cp) : 1;
                b += cp < 0x80 ? 1 : cp < 0x800 ? 2 : (codePoints && cp > 0xFFFF) ? 4
                    : Character.isSurrogate((char) cp) ? 2 : 3;
                c += width;
            }
        }

        String[] want = new String[data.length];
        List<int[]> wantIdents = new ArrayList<>();
        int prevEnd = 0;
        List<String> problems = new ArrayList<>();
        for (Token t : toks) {
            if (t.getType() == Token.EOF) break;
            int a = t.getStartIndex(), b = t.getStopIndex() + 1;
            if (t.getType() == GroovyLexer.RollBackOne && t.getChannel() != Token.DEFAULT_CHANNEL) {
                continue;
            }
            gap(units, prevEnd, a, want, byteAt);
            prevEnd = Math.max(prevEnd, b);
            String s = t.getText();
            if (t.getType() == GroovyLexer.NL) {
                if (s.startsWith("//") || s.startsWith("/*")) {
                    Arrays.fill(want, byteAt[a], byteAt[b], "Comment");
                }
                continue;
            }
            String kind = kinds.get(t.getTokenIndex());
            if (kind == null) {
                problems.add("token " + t + " is not in the tree");
                continue;
            }
            switch (kind) {
                case "GString":
                    // The text, and the `$` at the end.
                    Arrays.fill(want, byteAt[a], byteAt[b - 1], "String");
                    want[byteAt[b - 1]] = "Punctuation";
                    break;
                case "Path":
                    // The `.` and the name after it.
                    want[byteAt[a]] = "Punctuation";
                    Arrays.fill(want, byteAt[a + 1], byteAt[b], "Identifier");
                    wantIdents.add(new int[] {byteAt[a + 1], byteAt[b]});
                    break;
                case "SafeIndex":
                    want[byteAt[a]] = "Operator";
                    want[byteAt[a + 1]] = "Punctuation";
                    break;
                case "Not":
                    want[byteAt[a]] = "Operator";
                    Arrays.fill(want, byteAt[a + 1], byteAt[b], "Keyword");
                    break;
                default:
                    Arrays.fill(want, byteAt[a], byteAt[b], kind);
                    if (kind.startsWith("Identifier") || kind.contains("|Identifier")) {
                        wantIdents.add(new int[] {byteAt[a], byteAt[b]});
                    }
            }
        }
        gap(units, prevEnd, n, want, byteAt);
        if (!problems.isEmpty()) {
            note("the checker can't place a token", file + ": " + problems.get(0));
            return false;
        }

        String why = KNOWN.entrySet().stream()
            .filter(e -> file.endsWith(e.getKey())).map(Map.Entry::getValue).findFirst().orElse(null);
        if (why != null) {
            known.merge(why, 1, Integer::sum);
            return true;
        }

        String[] got = new String[data.length];
        List<int[]> gotIdents = new ArrayList<>();
        for (String line : tokFile.split("\n")) {
            if (line.isEmpty()) continue;
            String[] f = line.split(" ");
            int a = Integer.parseInt(f[0]), b = Integer.parseInt(f[1]);
            Arrays.fill(got, a, b, f[2]);
            if (f[2].equals("Identifier")) gotIdents.add(new int[] {a, b});
        }

        for (int i = 0; i < data.length; i++) {
            String w = want[i], g = got[i];
            boolean ok = w == null ? g == null
                : Arrays.asList(w.split("[|]")).contains(g) || (w.equals("String") && "Escape".equals(g));
            if (!ok) {
                note("groovy=" + w + " tergi=" + g, file + ":" + context(data, i));
                return false;
            }
        }
        // In a random text, each of tergi's identifiers has to be a token
        // that can be one.
        if (file.startsWith("random/")) {
            for (int[] g : gotIdents) {
                if (wantIdents.stream().noneMatch(w -> w[0] == g[0] && w[1] == g[1])) {
                    note("identifiers start or end in different places", file + ":" + context(data, g[0]));
                    return false;
                }
            }
            return true;
        }
        for (int i = 0; i < Math.max(wantIdents.size(), gotIdents.size()); i++) {
            int[] w = i < wantIdents.size() ? wantIdents.get(i) : null;
            int[] g = i < gotIdents.size() ? gotIdents.get(i) : null;
            if (w == null || g == null || w[0] != g[0] || w[1] != g[1]) {
                int first = w != null && g != null ? Math.min(w[0], g[0]) : w != null ? w[0] : g[0];
                note("identifiers start or end in different places", file + ":" + context(data, first));
                return false;
            }
        }
        return true;
    }

    /** Work out the color of each token in the tree. */
    static void visit(ParseTree tree, Map<Integer, String> kinds) {
        if (tree instanceof TerminalNode node) {
            Token t = node.getSymbol();
            if (t.getType() != Token.EOF) {
                kinds.put(t.getTokenIndex(), kind(t, (ParserRuleContext) node.getParent()));
            }
            return;
        }
        for (int i = 0; i < tree.getChildCount(); i++) visit(tree.getChild(i), kinds);
    }

    static boolean inside(ParseTree tree, Class<?> c) {
        for (ParseTree p = tree; p != null; p = p.getParent()) {
            if (c.isInstance(p)) return true;
        }
        return false;
    }

    /**
     * The color that tergi should give a token, which is under `parent`
     * in the tree, or in no tree if that's null.
     */
    static String kind(Token t, ParserRuleContext parent) {
        int type = t.getType();
        if (parent != null && inside(parent, GroovyParser.AnnotationNameContext.class)) return "Attribute";
        boolean name = parent instanceof GroovyParser.IdentifierContext
            || parent instanceof GroovyParser.KeywordsContext
            || parent instanceof GroovyParser.QualifiedNameElementContext;
        switch (type) {
            case GroovyLexer.AT:
                if (parent == null || parent instanceof GroovyParser.AnnotationContext) return "Attribute";
                if (parent instanceof GroovyParser.ClassDeclarationContext) return "Keyword";
                return "Operator";
            case GroovyLexer.Identifier:
            case GroovyLexer.CapitalizedIdentifier:
                return "Identifier";
            case GroovyLexer.IntegerLiteral:
            case GroovyLexer.FloatingPointLiteral:
                return "Number";
            case GroovyLexer.StringLiteral:
            case GroovyLexer.GStringEnd:
                return "String";
            case GroovyLexer.GStringBegin:
            case GroovyLexer.GStringPart:
                return "GString";
            case GroovyLexer.GStringPathPart:
                return "Path";
            case GroovyLexer.BooleanLiteral:
            case GroovyLexer.NullLiteral:
                if (name) words++;
                return name ? "Identifier" : "Constant";
            case GroovyLexer.SAFE_INDEX:
                return "SafeIndex";
            case GroovyLexer.NOT_IN:
            case GroovyLexer.NOT_INSTANCEOF:
                return "Not";
            case GroovyLexer.LPAREN: case GroovyLexer.RPAREN:
            case GroovyLexer.LBRACE: case GroovyLexer.RBRACE:
            case GroovyLexer.LBRACK: case GroovyLexer.RBRACK:
            case GroovyLexer.SEMI: case GroovyLexer.COMMA: case GroovyLexer.DOT:
            case GroovyLexer.ELLIPSIS: case GroovyLexer.METHOD_REFERENCE: case GroovyLexer.COLON:
                return "Punctuation";
            case GroovyLexer.BuiltInPrimitiveType:
                if (name) words++;
                return name ? "Identifier" : "Keyword";
            default:
                String literal = GroovyLexer.VOCABULARY.getLiteralName(type);
                boolean keyword = literal != null && Character.isLetter(literal.charAt(1));
                if (!keyword) return "Operator";
                if (name || CONTEXTUAL.contains(type)) words++;
                return name ? "Identifier" : "Keyword";
        }
    }

    /**
     * Mark the stray text between two tokens, and the `#!` lines there,
     * which the lexer skips. Each of those lines is a comment.
     */
    static void gap(int[] units, int from, int to, String[] want, int[] byteAt) {
        for (int i = from; i < to; i++) {
            int c = units[i];
            if (c == '#' && i + 1 < to && units[i + 1] == '!') {
                int end = i;
                while (end < to && units[end] != '\n' && units[end] != '\r') end++;
                Arrays.fill(want, byteAt[i], byteAt[end], "Comment");
                i = end - 1;
                continue;
            }
            // White space, and a backslash before a line break.
            boolean space = c == ' ' || c == '\t' || c == '\n' || c == '\r'
                || (c == '\\' && i + 1 < to);
            if (!space) Arrays.fill(want, byteAt[i], byteAt[i + 1], STRAY);
        }
    }

    /** The line of a byte, with ⟦ where the difference starts. */
    static String context(byte[] data, int at) {
        int start = at, end = at, line = 1;
        while (start > 0 && data[start - 1] != '\n') start--;
        while (end < data.length && data[end] != '\n') end++;
        for (int i = 0; i < start; i++) if (data[i] == '\n') line++;
        String before = new String(data, start, at - start, StandardCharsets.UTF_8);
        String after = new String(data, at, end - at, StandardCharsets.UTF_8);
        if (before.length() > 60) before = before.substring(before.length() - 60);
        if (after.length() > 40) after = after.substring(0, 40);
        return line + ": " + before + "⟦" + after;
    }
}
