// Checks tergi's Java tokens against javac's tokenizer and parser.
// Usage: Compare <work>
//
// javac parses each file in <work>/files.txt, and its tokenizer reads the
// file again for the tokens. From those we work out the color that each
// byte should get, and compare it with the color that tergi gave the byte
// in <work>/tokens. Comments are the text between tokens that isn't
// whitespace. Escapes count as strings, since javac doesn't mark them.
// We also check that each identifier starts and ends in the same place,
// since identifiers get their colors from their names.
//
// Contextual keywords, such as `var`, `record` and `yield`, are names to
// the tokenizer. They have to be keywords in tergi's tokens exactly where
// javac's trees show that the parser read them as keywords: `var` as the
// type of a variable, `record` before a record's name, and so on.
//
// Files that javac rejects are only counted, since the tests of the
// compiler hold many files with errors on purpose. So are the files
// with known differences, which `excuse` explains.

import java.net.URI;
import java.nio.charset.CharacterCodingException;
import java.nio.charset.CodingErrorAction;
import java.nio.charset.StandardCharsets;
import java.nio.ByteBuffer;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import javax.tools.Diagnostic;
import javax.tools.DiagnosticCollector;
import javax.tools.JavaFileObject;
import javax.tools.StandardJavaFileManager;

import com.sun.source.tree.CompilationUnitTree;
import com.sun.source.tree.ModuleTree.ModuleKind;
import com.sun.tools.javac.api.JavacTaskImpl;
import com.sun.tools.javac.api.JavacTool;
import com.sun.tools.javac.code.Flags;
import com.sun.tools.javac.parser.Scanner;
import com.sun.tools.javac.parser.ScannerFactory;
import com.sun.tools.javac.parser.Tokens.Token;
import com.sun.tools.javac.parser.Tokens.TokenKind;
import com.sun.tools.javac.tree.JCTree;
import com.sun.tools.javac.tree.JCTree.*;
import com.sun.tools.javac.tree.TreeInfo;
import com.sun.tools.javac.tree.TreeScanner;
import com.sun.tools.javac.util.Log;

public class Compare {
    // javac keeps every tree of a task in memory, so files go to it a few
    // hundred at a time.
    static final int BATCH = 500;
    static final int EXAMPLES = Integer.parseInt(System.getenv().getOrDefault("EXAMPLES", "8"));
    static final List<String> OPTIONS = List.of("--release", "27", "--enable-preview", "-proc:none");

    // The words that are only sometimes keywords.
    static final Set<String> CONTEXTUAL = Set.of(
        "var", "record", "yield", "sealed", "non", "permits", "when", "module", "open",
        "requires", "transitive", "exports", "opens", "to", "uses", "provides", "with");

    // A color that tergi never gives, for text between tokens that is
    // neither whitespace nor a comment.
    static final String STRAY = "stray text";

    // Files that javac's parser accepts, though javac rejects them later,
    // and that tergi reads differently.
    static final Map<String, String> KNOWN = Map.of(
        "test/langtools/tools/javac/diags/examples/DeconstructionpatternsNonVar.java",
        "`var` as the type of a record pattern, which javac rejects after parsing");

    static final Map<String, List<String>> differences = new LinkedHashMap<>();
    static final Map<String, Integer> known = new LinkedHashMap<>();
    static int compared, differing, rejected, notUtf8, words;

    public static void main(String[] args) throws Exception {
        Path work = Path.of(args[0]);
        List<Path> paths = new ArrayList<>();
        for (String line : Files.readAllLines(work.resolve("files.txt"))) {
            if (line.isEmpty()) continue;
            int tab = line.indexOf('\t');
            paths.add(Path.of(tab < 0 ? line : line.substring(tab + 1)));
        }
        JavacTool tool = JavacTool.create();
        for (int from = 0; from < paths.size(); from += BATCH) {
            batch(tool, work, paths, from, Math.min(from + BATCH, paths.size()));
        }

        System.out.println("A keyword that javac's parser reads as one is a Keyword; other contextual words are Identifiers.");
        differences.entrySet().stream()
            .sorted((a, b) -> b.getValue().size() - a.getValue().size())
            .forEach(e -> {
                System.out.println(e.getValue().size() + " times: " + e.getKey());
                e.getValue().stream().limit(EXAMPLES).forEach(x -> System.out.println("    " + x));
            });
        known.forEach((why, n) -> System.out.println("known difference in " + n + " files: " + why));
        System.out.printf(
            "%d files: %d compared, %d differ, %d rejected by javac, %d not UTF-8; %d contextual words checked%n",
            paths.size(), compared, differing, rejected, notUtf8, words);
        System.exit(differing > 0 ? 1 : 0);
    }

    static void note(String key, String example) {
        differences.computeIfAbsent(key, k -> new ArrayList<>()).add(example);
    }

    static void batch(JavacTool tool, Path work, List<Path> paths, int from, int to) throws Exception {
        var decoder = StandardCharsets.UTF_8.newDecoder()
            .onMalformedInput(CodingErrorAction.REPORT)
            .onUnmappableCharacter(CodingErrorAction.REPORT);
        Map<URI, Integer> index = new HashMap<>();
        Map<URI, byte[]> data = new HashMap<>();
        List<Path> batch = new ArrayList<>();
        for (int n = from; n < to; n++) {
            Path p = paths.get(n).toAbsolutePath();
            byte[] bytes = Files.readAllBytes(p);
            // tergi only lexes UTF-8, and javac would read other files
            // differently, so there's nothing to compare.
            try {
                decoder.decode(ByteBuffer.wrap(bytes));
            } catch (CharacterCodingException e) {
                notUtf8++;
                continue;
            }
            index.put(p.toUri(), n);
            data.put(p.toUri(), bytes);
            batch.add(p);
        }
        DiagnosticCollector<JavaFileObject> diags = new DiagnosticCollector<>();
        try (StandardJavaFileManager fm = tool.getStandardFileManager(diags, null, StandardCharsets.UTF_8)) {
            var task = (JavacTaskImpl) tool.getTask(
                null, fm, diags, OPTIONS, null, fm.getJavaFileObjectsFromPaths(batch));
            Iterable<? extends CompilationUnitTree> units = task.parse();
            Set<URI> bad = new HashSet<>();
            for (Diagnostic<? extends JavaFileObject> d : diags.getDiagnostics()) {
                if (d.getKind() == Diagnostic.Kind.ERROR && d.getSource() != null) {
                    bad.add(d.getSource().toUri());
                }
            }
            ScannerFactory scanners = ScannerFactory.instance(task.getContext());
            Log log = Log.instance(task.getContext());
            for (CompilationUnitTree u : units) {
                URI uri = u.getSourceFile().toUri();
                if (bad.contains(uri)) {
                    rejected++;
                    continue;
                }
                log.useSource(u.getSourceFile());
                String src = u.getSourceFile().getCharContent(true).toString();
                Path rel = work.toAbsolutePath().relativize(Path.of(uri));
                Path tok = work.resolve("tokens").resolve(index.get(uri) + ".tok");
                if (!Files.exists(tok)) {
                    differing++;
                    System.out.println(rel + ": tergi wrote no tokens for it");
                    continue;
                }
                compared++;
                if (!check(rel.toString(), src, data.get(uri), (JCCompilationUnit) u, scanners, Files.readString(tok))) {
                    differing++;
                }
            }
        }
    }

    /** Whether tergi's tokens agree with javac's on one file. */
    static boolean check(String file, String src, byte[] data, JCCompilationUnit unit,
                         ScannerFactory scanners, String tokFile) {
        // The byte offset of each char offset in src.
        int[] byteAt = new int[src.length() + 1];
        for (int i = 0, b = 0; i <= src.length(); i++) {
            byteAt[i] = b;
            if (i < src.length()) {
                char c = src.charAt(i);
                b += c < 0x80 ? 1 : c < 0x800 ? 2 : Character.isSurrogate(c) ? 2 : 3;
            }
        }

        List<Token> toks = new ArrayList<>();
        Scanner s = scanners.newScanner(src, true);
        for (s.nextToken(); s.token().kind != TokenKind.EOF; s.nextToken()) {
            toks.add(s.token());
        }
        Map<Integer, Integer> at = new HashMap<>();
        String[] kinds = new String[toks.size()];
        for (int i = 0; i < toks.size(); i++) {
            at.put(toks.get(i).pos, i);
            kinds[i] = kind(toks.get(i));
        }

        // Annotations: the `@` and the name after it.
        for (int i = 0; i < toks.size(); i++) {
            if (toks.get(i).kind != TokenKind.MONKEYS_AT) continue;
            if (i + 1 < toks.size() && toks.get(i + 1).kind == TokenKind.INTERFACE) {
                kinds[i] = "Keyword";
                continue;
            }
            int j = i + 1;
            if (j < toks.size() && toks.get(j).kind == TokenKind.IDENTIFIER) {
                kinds[j++] = "Attribute";
                while (j + 1 < toks.size() && toks.get(j).kind == TokenKind.DOT
                       && toks.get(j + 1).kind == TokenKind.IDENTIFIER) {
                    kinds[j++] = "Attribute";
                    kinds[j++] = "Attribute";
                }
            }
        }

        // Contextual keywords, from the trees.
        List<String> problems = new ArrayList<>();
        class Keywords extends TreeScanner {
            int index(int pos) {
                Integer i = at.get(pos);
                if (i == null) {
                    problems.add("no token starts at " + pos);
                    return -1;
                }
                return i;
            }

            void keyword(int i, String word) {
                if (i < 0 || i >= toks.size() || toks.get(i).kind != TokenKind.IDENTIFIER
                    || !toks.get(i).name().toString().equals(word)) {
                    problems.add("expected `" + word + "` at token " + i);
                    return;
                }
                kinds[i] = "Keyword";
            }

            void keywordBefore(JCTree tree, String word) {
                int i = index(TreeInfo.getStartPos(tree));
                keyword(i < 0 ? -1 : i - 1, word);
            }

            // `sealed` and `non-sealed` among the modifiers of a class,
            // outside of the arguments of annotations.
            void sealed(JCClassDecl t) {
                long flags = t.mods.flags;
                int depth = 0;
                for (int i = index(t.mods.pos), end = index(t.pos); i >= 0 && i < end; i++) {
                    Token k = toks.get(i);
                    if (k.kind == TokenKind.LPAREN) depth++;
                    if (k.kind == TokenKind.RPAREN) depth--;
                    if (depth != 0 || k.kind != TokenKind.IDENTIFIER) continue;
                    String name = k.name().toString();
                    if (name.equals("non") && (flags & Flags.NON_SEALED) != 0 && i + 2 < end
                        && toks.get(i + 1).kind == TokenKind.SUB
                        && toks.get(i + 2).kind == TokenKind.IDENTIFIER
                        && toks.get(i + 2).name().toString().equals("sealed")) {
                        kinds[i] = kinds[i + 1] = kinds[i + 2] = "Keyword";
                        i += 2;
                    } else if (name.equals("sealed") && (flags & Flags.SEALED) != 0) {
                        kinds[i] = "Keyword";
                    }
                }
            }

            @Override
            public void visitVarType(JCVarType t) {
                keyword(index(t.pos), "var");
                super.visitVarType(t);
            }

            @Override
            public void visitClassDef(JCClassDecl t) {
                if ((t.mods.flags & Flags.RECORD) != 0) keyword(index(t.pos), "record");
                if ((t.mods.flags & (Flags.SEALED | Flags.NON_SEALED)) != 0) sealed(t);
                if (t.permitting.nonEmpty()) keywordBefore(t.permitting.head, "permits");
                super.visitClassDef(t);
            }

            // The expression after the `->` of a rule in a switch
            // expression is a yield statement too, without the word.
            @Override
            public void visitYield(JCYield t) {
                if (TreeInfo.getStartPos(t.value) != t.pos) keyword(index(t.pos), "yield");
                super.visitYield(t);
            }

            @Override
            public void visitCase(JCCase t) {
                if (t.guard != null) keywordBefore(t.guard, "when");
                super.visitCase(t);
            }

            @Override
            public void visitModuleDef(JCModuleDecl t) {
                int i = index(t.pos);
                keyword(i, "module");
                if (t.getModuleType() == ModuleKind.OPEN) keyword(i - 1, "open");
                super.visitModuleDef(t);
            }

            @Override
            public void visitRequires(JCRequires t) {
                int i = index(t.pos);
                keyword(i, "requires");
                for (int j = i + 1, end = index(TreeInfo.getStartPos(t.moduleName)); j < end; j++) {
                    if (toks.get(j).kind == TokenKind.IDENTIFIER) keyword(j, "transitive");
                }
                super.visitRequires(t);
            }

            @Override
            public void visitExports(JCExports t) {
                keyword(index(t.pos), "exports");
                if (t.moduleNames != null && t.moduleNames.nonEmpty()) keywordBefore(t.moduleNames.head, "to");
                super.visitExports(t);
            }

            @Override
            public void visitOpens(JCOpens t) {
                keyword(index(t.pos), "opens");
                if (t.moduleNames != null && t.moduleNames.nonEmpty()) keywordBefore(t.moduleNames.head, "to");
                super.visitOpens(t);
            }

            @Override
            public void visitProvides(JCProvides t) {
                keyword(index(t.pos), "provides");
                if (t.implNames.nonEmpty()) keywordBefore(t.implNames.head, "with");
                super.visitProvides(t);
            }

            @Override
            public void visitUses(JCUses t) {
                keyword(index(t.pos), "uses");
                super.visitUses(t);
            }

            @Override
            public void visitModuleImport(JCModuleImport t) {
                keyword(index(t.pos) + 1, "module");
                super.visitModuleImport(t);
            }
        }
        unit.accept(new Keywords());
        if (!problems.isEmpty()) {
            note("the checker can't place a keyword", file + ": " + problems.get(0));
            return false;
        }

        // The color that each byte should get.
        String[] want = new String[data.length];
        List<int[]> wantIdents = new ArrayList<>();
        int prev = 0;
        for (int i = 0; i < toks.size(); i++) {
            Token t = toks.get(i);
            gap(src, prev, t.pos, want, byteAt);
            Arrays.fill(want, byteAt[t.pos], byteAt[t.endPos], kinds[i]);
            if (kinds[i].equals("Identifier")) wantIdents.add(new int[] {byteAt[t.pos], byteAt[t.endPos]});
            if (t.kind == TokenKind.IDENTIFIER && CONTEXTUAL.contains(t.name().toString())) words++;
            prev = t.endPos;
        }
        gap(src, prev, src.length(), want, byteAt);

        String why = excuse(file, src, toks, want, byteAt);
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
            boolean ok = w == null ? g == null : w.equals(g) || (w.equals("String") && "Escape".equals(g));
            if (!ok) {
                note("javac=" + w + " tergi=" + g, file + ":" + context(data, i));
                return false;
            }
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

    /**
     * Says why tergi's tokens for a file are known to differ, or returns
     * null. A Unicode escape such as `\u0041` stands for a character
     * anywhere in the code, but tergi only reads them in strings.
     * Outside of strings and comments, a backslash can only start one.
     */
    static String excuse(String file, String src, List<Token> toks, String[] want, int[] byteAt) {
        for (var e : KNOWN.entrySet()) {
            if (file.endsWith(e.getKey())) return e.getValue();
        }
        for (Token t : toks) {
            boolean literal = t.kind == TokenKind.STRINGLITERAL || t.kind == TokenKind.CHARLITERAL;
            char first = src.charAt(t.pos);
            if (literal && first != '"' && first != '\'') return "Unicode escapes outside of strings";
        }
        for (int i = 0; i < src.length(); i++) {
            String w = want[byteAt[i]];
            if (src.charAt(i) == '\\' && !"String".equals(w) && !"Comment".equals(w)) {
                return "Unicode escapes outside of strings";
            }
        }
        return null;
    }

    /** The color that tergi should give a token, before looking at trees. */
    static String kind(Token t) {
        switch (t.kind) {
            case IDENTIFIER: return "Identifier";
            case TRUE: case FALSE: case NULL: return "Constant";
            case INTLITERAL: case LONGLITERAL: case FLOATLITERAL: case DOUBLELITERAL: return "Number";
            case CHARLITERAL: case STRINGLITERAL: case STRINGFRAGMENT: return "String";
            case LPAREN: case RPAREN: case LBRACE: case RBRACE: case LBRACKET: case RBRACKET:
            case SEMI: case COMMA: case DOT: case ELLIPSIS: case COLCOL: case COLON:
                return "Punctuation";
            case MONKEYS_AT: return "Attribute";
            case UNDERSCORE: return "Keyword";
            case ERROR: return "an error";
            default:
                String name = t.kind.name;
                return name != null && Character.isLetter(name.charAt(0)) ? "Keyword" : "Operator";
        }
    }

    /** Mark the comments and stray text between two tokens. */
    static void gap(String src, int from, int to, String[] want, int[] byteAt) {
        int i = from;
        while (i < to) {
            int end;
            String kind;
            if (src.startsWith("//", i)) {
                end = i;
                while (end < to && src.charAt(end) != '\n' && src.charAt(end) != '\r') end++;
                kind = "Comment";
            } else if (src.startsWith("/*", i)) {
                int close = src.indexOf("*/", i + 2);
                end = close < 0 || close + 2 > to ? to : close + 2;
                kind = "Comment";
            } else {
                char c = src.charAt(i);
                end = i + 1;
                // A Ctrl-Z at the very end is allowed too.
                boolean space = c == ' ' || c == '\t' || c == '\f' || c == '\n' || c == '\r'
                    || (c == '\u001A' && end == src.length());
                kind = space ? null : STRAY;
            }
            if (kind != null) Arrays.fill(want, byteAt[i], byteAt[end], kind);
            i = end;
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
