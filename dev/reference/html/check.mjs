// Checks tergi's HTML tokens against parse5. Usage:
//
//   node check.mjs prepare <work>
//   node check.mjs compare <work>
//
// parse5 parses each file as a document, so its tree builder switches its
// tokenizer to RCDATA, RAWTEXT and the other states, as the standard says.
// We hook its tokenizer to see each character it consumes, the state it
// consumes it in and the state it leaves, which tokens it emits and where
// each character reference is. From that we work out the color that each
// byte should have, as src/highlight/html.rs gives colors: tag names get
// the keyword color, attribute names the attribute color, and so on.
//
// The contents of scripts, and the values of event handler attributes such
// as onclick, are JavaScript or JSON. `prepare` writes each of them to a
// file of its own, so that tergi lexes it alone, and `compare` checks that
// tergi's tokens in the document are the same.
//
// The standard has changed in two ways that parse5 8.1.1 doesn't follow
// yet. A select element no longer has insertion modes of its own, so the
// tags in it are read as they are anywhere else, and `<?` starts a
// processing instruction. Where parse5 drops a tag in a select that the
// standard reads, we stop comparing the file there and count it as known.
// A processing instruction ends where parse5's bogus comment ends, so we
// color what parse5 calls a comment as the standard reads it. parse5 also
// reads `<![CDATA[` at an HTML integration point, such as SVG's desc, as
// a bogus comment, where the standard reads a CDATA section. We patch its
// tokenizer to follow the standard there.

import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import {
  parse,
  Parser,
  Tokenizer,
  InsertionMode,
  Token,
} from "/opt/reference/node_modules/parse5/dist/index.js";

const CORPUS = "/opt/corpus";
const LOCK = "/opt/reference/package-lock.json";

// The states of parse5 8.1.1's tokenizer, which it doesn't export.
const S = Object.fromEntries(
  [
    "DATA", "RCDATA", "RAWTEXT", "SCRIPT_DATA", "PLAINTEXT", "TAG_OPEN", "END_TAG_OPEN",
    "TAG_NAME", "RCDATA_LESS_THAN_SIGN", "RCDATA_END_TAG_OPEN", "RCDATA_END_TAG_NAME",
    "RAWTEXT_LESS_THAN_SIGN", "RAWTEXT_END_TAG_OPEN", "RAWTEXT_END_TAG_NAME",
    "SCRIPT_DATA_LESS_THAN_SIGN", "SCRIPT_DATA_END_TAG_OPEN", "SCRIPT_DATA_END_TAG_NAME",
    "SCRIPT_DATA_ESCAPE_START", "SCRIPT_DATA_ESCAPE_START_DASH", "SCRIPT_DATA_ESCAPED",
    "SCRIPT_DATA_ESCAPED_DASH", "SCRIPT_DATA_ESCAPED_DASH_DASH",
    "SCRIPT_DATA_ESCAPED_LESS_THAN_SIGN", "SCRIPT_DATA_ESCAPED_END_TAG_OPEN",
    "SCRIPT_DATA_ESCAPED_END_TAG_NAME", "SCRIPT_DATA_DOUBLE_ESCAPE_START",
    "SCRIPT_DATA_DOUBLE_ESCAPED", "SCRIPT_DATA_DOUBLE_ESCAPED_DASH",
    "SCRIPT_DATA_DOUBLE_ESCAPED_DASH_DASH", "SCRIPT_DATA_DOUBLE_ESCAPED_LESS_THAN_SIGN",
    "SCRIPT_DATA_DOUBLE_ESCAPE_END", "BEFORE_ATTRIBUTE_NAME", "ATTRIBUTE_NAME",
    "AFTER_ATTRIBUTE_NAME", "BEFORE_ATTRIBUTE_VALUE", "ATTRIBUTE_VALUE_DOUBLE_QUOTED",
    "ATTRIBUTE_VALUE_SINGLE_QUOTED", "ATTRIBUTE_VALUE_UNQUOTED", "AFTER_ATTRIBUTE_VALUE_QUOTED",
    "SELF_CLOSING_START_TAG", "BOGUS_COMMENT", "MARKUP_DECLARATION_OPEN", "COMMENT_START",
    "COMMENT_START_DASH", "COMMENT", "COMMENT_LESS_THAN_SIGN", "COMMENT_LESS_THAN_SIGN_BANG",
    "COMMENT_LESS_THAN_SIGN_BANG_DASH", "COMMENT_LESS_THAN_SIGN_BANG_DASH_DASH",
    "COMMENT_END_DASH", "COMMENT_END", "COMMENT_END_BANG", "DOCTYPE", "BEFORE_DOCTYPE_NAME",
    "DOCTYPE_NAME", "AFTER_DOCTYPE_NAME", "AFTER_DOCTYPE_PUBLIC_KEYWORD",
    "BEFORE_DOCTYPE_PUBLIC_IDENTIFIER", "DOCTYPE_PUBLIC_IDENTIFIER_DOUBLE_QUOTED",
    "DOCTYPE_PUBLIC_IDENTIFIER_SINGLE_QUOTED", "AFTER_DOCTYPE_PUBLIC_IDENTIFIER",
    "BETWEEN_DOCTYPE_PUBLIC_AND_SYSTEM_IDENTIFIERS", "AFTER_DOCTYPE_SYSTEM_KEYWORD",
    "BEFORE_DOCTYPE_SYSTEM_IDENTIFIER", "DOCTYPE_SYSTEM_IDENTIFIER_DOUBLE_QUOTED",
    "DOCTYPE_SYSTEM_IDENTIFIER_SINGLE_QUOTED", "AFTER_DOCTYPE_SYSTEM_IDENTIFIER",
    "BOGUS_DOCTYPE", "CDATA_SECTION", "CDATA_SECTION_BRACKET", "CDATA_SECTION_END",
    "CHARACTER_REFERENCE", "AMBIGUOUS_AMPERSAND",
  ].map((name, i) => [name, i]),
);

// The kinds of tergi's tokens, as numbers. 0 is plain text.
const KINDS = [
  "", "Comment", "String", "Escape", "Number", "Constant", "Keyword", "Type", "Attribute",
  "Lifetime", "Operator", "Punctuation", "Identifier",
];
const K = Object.fromEntries(KINDS.map((k, i) => [k, i]));

// What a character is in a tag or a DOCTYPE, from the state that consumed
// it. Tag names come from the tokens instead, because parse5 reads the
// names of end tags in RCDATA and RAWTEXT in one step.
const R = { PLAIN: 0, ATTR: 1, STRING: 2, PUNCT: 3, NAME: 4, CDATA: 5 };

const isWs = (cp) => cp === 9 || cp === 10 || cp === 12 || cp === 13 || cp === 32;
const isAlpha = (cp) => (cp >= 65 && cp <= 90) || (cp >= 97 && cp <= 122);

function role(before, after, cp) {
  const ws = isWs(cp);
  switch (before) {
    case S.BEFORE_ATTRIBUTE_NAME:
    case S.AFTER_ATTRIBUTE_VALUE_QUOTED:
    case S.SELF_CLOSING_START_TAG:
      return ws || cp === 0x2f ? R.PLAIN : cp === 0x3e ? R.PUNCT : R.ATTR;
    case S.ATTRIBUTE_NAME:
    case S.AFTER_ATTRIBUTE_NAME:
      return ws || cp === 0x2f ? R.PLAIN : cp === 0x3e || cp === 0x3d ? R.PUNCT : R.ATTR;
    case S.BEFORE_ATTRIBUTE_VALUE:
      return ws ? R.PLAIN : cp === 0x3e ? R.PUNCT : R.STRING;
    case S.ATTRIBUTE_VALUE_DOUBLE_QUOTED:
    case S.ATTRIBUTE_VALUE_SINGLE_QUOTED:
    case S.CHARACTER_REFERENCE:
    case S.AMBIGUOUS_AMPERSAND:
      return R.STRING;
    case S.ATTRIBUTE_VALUE_UNQUOTED:
      return ws ? R.PLAIN : cp === 0x3e ? R.PUNCT : R.STRING;
    case S.DOCTYPE:
    case S.BEFORE_DOCTYPE_NAME:
    case S.DOCTYPE_NAME:
      return ws ? R.PLAIN : cp === 0x3e ? R.PUNCT : R.NAME;
    case S.AFTER_DOCTYPE_NAME:
      if (after === S.AFTER_DOCTYPE_PUBLIC_KEYWORD || after === S.AFTER_DOCTYPE_SYSTEM_KEYWORD)
        return R.NAME;
      return cp === 0x3e ? R.PUNCT : R.PLAIN;
    case S.AFTER_DOCTYPE_PUBLIC_KEYWORD:
    case S.BEFORE_DOCTYPE_PUBLIC_IDENTIFIER:
    case S.AFTER_DOCTYPE_PUBLIC_IDENTIFIER:
    case S.BETWEEN_DOCTYPE_PUBLIC_AND_SYSTEM_IDENTIFIERS:
    case S.AFTER_DOCTYPE_SYSTEM_KEYWORD:
    case S.BEFORE_DOCTYPE_SYSTEM_IDENTIFIER:
      if (
        after === S.DOCTYPE_PUBLIC_IDENTIFIER_DOUBLE_QUOTED ||
        after === S.DOCTYPE_PUBLIC_IDENTIFIER_SINGLE_QUOTED ||
        after === S.DOCTYPE_SYSTEM_IDENTIFIER_DOUBLE_QUOTED ||
        after === S.DOCTYPE_SYSTEM_IDENTIFIER_SINGLE_QUOTED
      )
        return R.STRING;
      return cp === 0x3e ? R.PUNCT : R.PLAIN;
    case S.DOCTYPE_PUBLIC_IDENTIFIER_DOUBLE_QUOTED:
    case S.DOCTYPE_PUBLIC_IDENTIFIER_SINGLE_QUOTED:
    case S.DOCTYPE_SYSTEM_IDENTIFIER_DOUBLE_QUOTED:
    case S.DOCTYPE_SYSTEM_IDENTIFIER_SINGLE_QUOTED:
      return cp === 0x3e ? R.PUNCT : R.STRING;
    case S.AFTER_DOCTYPE_SYSTEM_IDENTIFIER:
    case S.BOGUS_DOCTYPE:
      return cp === 0x3e ? R.PUNCT : R.PLAIN;
    case S.CDATA_SECTION:
    case S.CDATA_SECTION_BRACKET:
    case S.CDATA_SECTION_END:
      return R.CDATA;
    default:
      return R.PLAIN;
  }
}

// What the hooks below record about the document being parsed.
let rec = null;

function hook(proto, name, f) {
  const orig = proto[name];
  if (typeof orig !== "function") throw new Error(`parse5 has no method ${name}`);
  proto[name] = function (...args) {
    return f.call(this, orig, ...args);
  };
}

const T = Tokenizer.prototype;
const P = Parser.prototype;

hook(T, "_callState", function (orig, cp) {
  const off = this.preprocessor.offset;
  const before = this.state;
  orig.call(this, cp);
  if (cp < 0) return;
  const after = this.state;
  const r = role(before, after, cp);
  rec.roles[off] = r;
  if (cp > 0xffff) rec.roles[off + 1] = r;
  if (before === S.AFTER_DOCTYPE_NAME && r === R.NAME) rec.roles.fill(R.NAME, off, off + 6);
  if (before === S.MARKUP_DECLARATION_OPEN && after === S.CDATA_SECTION)
    rec.roles.fill(R.CDATA, off - 2, off + 7);
  // `</>` is dropped, and tergi shows it as a comment.
  if (before === S.END_TAG_OPEN && cp === 0x3e) rec.comments.push([off - 2, off + 1]);
});

hook(T, "_stateCharacterReference", function (orig) {
  const start = this.preprocessor.droppedBufferSize + this.entityStartPos;
  const inAttribute = this._isCharacterReferenceInAttribute();
  orig.call(this);
  const end = this.preprocessor.offset + 1;
  if (end - 1 > start) rec.refs.push([start, end, inAttribute]);
});

// The standard reads a CDATA section wherever the adjusted current node
// isn't an HTML element, which parse5 doesn't at integration points.
hook(T, "_stateMarkupDeclarationOpen", function (orig, cp) {
  const saved = this.inForeignNode;
  this.inForeignNode = this.handler.currentNotInHTML;
  try {
    orig.call(this, cp);
  } finally {
    this.inForeignNode = saved;
  }
});

// The tree builder can change a tag's name, as it does for `image`, and
// those of its attributes, so we take them before it sees the tag.
hook(T, "emitCurrentTagToken", function (orig) {
  const ct = this.currentToken;
  if (ct.type === Token.TokenType.END_TAG) closeScript(ct.location.startOffset);
  const tag = tagOf(ct, -1);
  orig.call(this);
  tag.end = ct.location.endOffset;
  tag.emitted = true;
  rec.tags.push(tag);
});

hook(T, "emitCurrentComment", function (orig, ct) {
  orig.call(this, ct);
  rec.comments.push([ct.location.startOffset, ct.location.endOffset]);
});

hook(T, "emitCurrentDoctype", function (orig, ct) {
  orig.call(this, ct);
  rec.doctypes.push([ct.location.startOffset, ct.location.endOffset]);
});

// The states in which the text ending drops the tag being read.
const TAG_STATES = new Set([
  S.TAG_NAME, S.BEFORE_ATTRIBUTE_NAME, S.ATTRIBUTE_NAME, S.AFTER_ATTRIBUTE_NAME,
  S.BEFORE_ATTRIBUTE_VALUE, S.ATTRIBUTE_VALUE_DOUBLE_QUOTED, S.ATTRIBUTE_VALUE_SINGLE_QUOTED,
  S.ATTRIBUTE_VALUE_UNQUOTED, S.AFTER_ATTRIBUTE_VALUE_QUOTED, S.SELF_CLOSING_START_TAG,
]);

hook(T, "_emitEOFToken", function (orig) {
  const ct = this.currentToken;
  const end = this.preprocessor.droppedBufferSize + this.preprocessor.html.length;
  if (
    ct &&
    (ct.type === Token.TokenType.START_TAG || ct.type === Token.TokenType.END_TAG) &&
    TAG_STATES.has(this.state)
  ) {
    closeScript(ct.location.startOffset);
    rec.tags.push(tagOf(ct, end));
  }
  closeScript(end);
  orig.call(this);
});

function tagOf(ct, end) {
  return {
    start: ct.location.startOffset,
    end,
    emitted: false,
    endTag: ct.type === Token.TokenType.END_TAG,
    name: ct.tagName,
    selfClosing: ct.selfClosing,
    attrs: ct.attrs.map((a) => ({ name: a.name, value: a.value })),
    attrLocations: { ...ct.location.attrs },
  };
}

hook(P, "_switchToTextParsing", function (orig, token, state) {
  orig.call(this, token, state);
  if (state === S.SCRIPT_DATA)
    rec.script = { start: token.location.endOffset, lang: scriptLanguage(token.attrs) };
});

function closeScript(end) {
  if (!rec.script) return;
  if (rec.script.lang) rec.regions.push([rec.script.start, end, rec.script.lang]);
  rec.script = null;
}

// The tags that the select insertion modes drop, which the standard now
// reads as anywhere else, and which change the tokenizer's state.
const SELECT = new Set([
  "style", "title", "xmp", "iframe", "noembed", "noframes", "noscript", "plaintext", "svg",
  "math",
]);

hook(P, "_startTagOutsideForeignContent", function (orig, token) {
  const mode = this.insertionMode;
  if (
    (mode === InsertionMode.IN_SELECT || mode === InsertionMode.IN_SELECT_IN_TABLE) &&
    SELECT.has(token.tagName)
  )
    rec.select ??= token.location.startOffset;
  orig.call(this, token);
});

const JAVASCRIPT_TYPES = new Set([
  "application/ecmascript", "application/javascript", "application/x-ecmascript",
  "application/x-javascript", "text/ecmascript", "text/javascript", "text/javascript1.0",
  "text/javascript1.1", "text/javascript1.2", "text/javascript1.3", "text/javascript1.4",
  "text/javascript1.5", "text/jscript", "text/livescript", "text/x-ecmascript",
  "text/x-javascript",
]);

// The language of a script, from the script block's type string as the
// standard works it out. The tokenizer has decoded the attributes.
function scriptLanguage(attrs) {
  const get = (name) => attrs.find((a) => a.name === name)?.value;
  const type = get("type");
  const language = get("language");
  let ty;
  if (type === "" || (type === undefined && (language === undefined || language === "")))
    return "JavaScript";
  else if (type !== undefined) ty = type.replace(/^[\t\n\f\r ]+|[\t\n\f\r ]+$/g, "");
  else ty = `text/${language}`;
  ty = ty.replace(/[A-Z]+/g, (s) => s.toLowerCase());
  if (ty === "module" || JAVASCRIPT_TYPES.has(ty)) return "JavaScript";
  if (ty === "importmap" || ty === "speculationrules") return "Json";
  const essence = ty.split(";")[0].trim();
  const slash = essence.indexOf("/");
  if (essence === "application/json" || essence === "text/json") return "Json";
  if (slash >= 0 && essence.slice(slash + 1).endsWith("+json")) return "Json";
  return null;
}

// Parses `src` and works out the kind of each of its UTF-16 code units,
// and where its scripts and event handlers are, also in code units.
function analyze(src) {
  rec = {
    roles: new Uint8Array(src.length + 8),
    refs: [],
    tags: [],
    comments: [],
    doctypes: [],
    regions: [],
    script: null,
    select: null,
  };
  parse(src, { sourceCodeLocationInfo: true, scriptingEnabled: true });
  const r = rec;
  rec = null;
  // The tokenizer reads a CR LF as one line feed, and the LF as part of
  // the CR.
  for (let i = src.indexOf("\r\n"); i >= 0; i = src.indexOf("\r\n", i + 1))
    r.roles[i + 1] = r.roles[i];
  const kinds = new Uint8Array(src.length);
  for (let i = 0; i < src.length; i++) if (r.roles[i] === R.CDATA) kinds[i] = K.String;
  const fromRole = [K[""], K.Attribute, K.String, K.Punctuation, K.Keyword, K.String];
  for (const t of r.tags) {
    for (let i = t.start; i < t.end; i++) kinds[i] = fromRole[r.roles[i]];
    const name = t.start + (t.endTag ? 2 : 1);
    kinds.fill(K.Punctuation, t.start, name);
    kinds.fill(K.Keyword, name, Math.min(name + t.name.length, t.end));
    if (t.emitted) {
      kinds[t.end - 1] = K.Punctuation;
      if (t.selfClosing) kinds[t.end - 2] = K.Punctuation;
    }
  }
  // A comment or DOCTYPE that the text ends ends one past it.
  for (let [s, e] of r.doctypes) {
    e = Math.min(e, src.length);
    for (let i = s; i < e; i++) kinds[i] = fromRole[r.roles[i]];
    kinds.fill(K.Punctuation, s, s + 2);
    kinds.fill(K.Keyword, s + 2, s + 9);
  }
  for (let [s, e] of r.comments) {
    e = Math.min(e, src.length);
    kinds.fill(K.Comment, s, e);
    if (src.startsWith("<?", s)) instruction(src, s, e, kinds);
  }
  for (const [s, e] of r.refs) kinds.fill(K.Escape, s, e);
  // Event handlers, unless a character reference changes what the
  // script sees.
  for (const t of r.tags) {
    if (t.endTag) continue;
    for (const a of t.attrs) {
      const loc = t.attrLocations[a.name];
      if (!/^on[a-z]+$/.test(a.name) || !loc) continue;
      const nameEnd = loc.startOffset + a.name.length;
      // In a tag that the text ends, the last value goes on to the end.
      const end = !t.emitted && loc.endOffset <= nameEnd ? src.length : loc.endOffset;
      let p = nameEnd;
      while (p < end && isWs(src.charCodeAt(p))) p++;
      if (src[p] !== "=") continue;
      p++;
      while (p < end && isWs(src.charCodeAt(p))) p++;
      let [s, e] = [p, end];
      if (src[p] === '"' || src[p] === "'") {
        const close = src.indexOf(src[p], p + 1);
        [s, e] = [p + 1, close < 0 || close >= end ? end : close];
      }
      if (r.refs.some(([rs, re]) => rs >= s && re <= e)) continue;
      r.regions.push([s, e, "JavaScript"]);
    }
  }
  r.regions.sort((a, b) => a[0] - b[0]);
  return { kinds, regions: r.regions, select: r.select };
}

// parse5 reads `<?` as the start of a bogus comment, but the standard now
// has processing instructions. Both end at the same `>`. Color the comment
// from `s` to `e` as a processing instruction if the standard reads one.
function instruction(src, s, e, kinds) {
  const m = /^[A-Za-z_][A-Za-z0-9_-]*/.exec(src.slice(s + 2, Math.min(e, s + 4096)));
  if (e === s + 2) {
    kinds.fill(K.Punctuation, s, e);
    return;
  }
  if (!m) return;
  const target = s + 2 + m[0].length;
  const next = target < e ? src.charCodeAt(target) : -1;
  if (next >= 0 && !isWs(next) && next !== 0x3f && next !== 0x3e) return;
  if (/^(xml|xml-stylesheet)$/i.test(m[0])) return;
  kinds.fill(K[""], s, e);
  kinds.fill(K.Punctuation, s, s + 2);
  kinds.fill(K.Keyword, s + 2, target);
  if (src[e - 1] === ">") {
    const q = e - 2 >= target && src[e - 2] === "?" ? e - 2 : e - 1;
    kinds.fill(K.Punctuation, q, e);
  }
}

// The byte offset of each UTF-16 offset in src.
function byteOffsets(src) {
  const byte = new Int32Array(src.length + 1);
  let b = 0;
  for (let i = 0; i < src.length; i++) {
    byte[i] = b;
    const c = src.charCodeAt(i);
    if (c < 0x80) b += 1;
    else if (c < 0x800) b += 2;
    else if (c >= 0xd800 && c < 0xdc00 && i + 1 < src.length) {
      b += 4;
      byte[++i] = b;
    } else b += 3;
  }
  byte[src.length] = b;
  return byte;
}

const utf8 = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });

function readUtf8(file) {
  const data = fs.readFileSync(file);
  try {
    return { data, src: utf8.decode(data) };
  } catch {
    return { data, src: null };
  }
}

// Reads tergi's tokens into a kind for each byte, and whether each byte
// starts an identifier.
function readTokens(file, size, at = 0, kinds = new Uint8Array(size), ids = new Uint8Array(size)) {
  for (const line of fs.readFileSync(file, "utf8").split("\n")) {
    if (!line) continue;
    const [s, e, kind] = line.split(" ");
    kinds.fill(K[kind], at + +s, at + +e);
    if (kind === "Identifier") ids[at + +s] = 1;
  }
  return { kinds, ids };
}

// The corpus: html5lib's tests, the HTML files of a few projects, and
// random texts.
function collect(work) {
  const corpus = path.join(work, "corpus");
  const stamp = path.join(work, "corpus.stamp");
  const want = fs.readFileSync(path.join(CORPUS, "stamp"), "utf8") + fs.readFileSync(LOCK, "utf8");
  if (!fs.existsSync(stamp) || fs.readFileSync(stamp, "utf8") !== want) {
    fs.rmSync(corpus, { recursive: true, force: true });
    fs.rmSync(stamp, { force: true });
    // cp -a would keep the SELinux label of the image's files, which is
    // private to this container, so the dev image couldn't read the copy.
    execFileSync("cp", ["-R", "--preserve=mode,timestamps", CORPUS, corpus]);
    fs.writeFileSync(stamp, want);
  }
  const files = [];
  const walk = (dir) => {
    for (const e of fs.readdirSync(dir, { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : 1))) {
      const p = path.join(dir, e.name);
      if (e.isDirectory()) walk(p);
      else if (e.isFile() && /\.html?$/.test(e.name)) files.push(p);
    }
  };
  walk(corpus);
  return files.concat(html5lib(work), random(work));
}

// The inputs of html5lib's tokenizer and tree construction tests, each in
// a file of its own.
function html5lib(work) {
  const out = path.join(work, "html5lib");
  fs.rmSync(out, { recursive: true, force: true });
  const files = [];
  const write = (dir, n, text) => {
    // Lone surrogates can't be written as UTF-8.
    if (!text.isWellFormed()) return;
    fs.mkdirSync(dir, { recursive: true });
    const f = path.join(dir, `${String(n).padStart(4, "0")}.html`);
    fs.writeFileSync(f, text);
    files.push(f);
  };
  const tests = path.join(CORPUS, "..", "html5lib-tests");
  for (const name of fs.readdirSync(path.join(tests, "tokenizer")).sort()) {
    if (!name.endsWith(".test")) continue;
    const json = JSON.parse(fs.readFileSync(path.join(tests, "tokenizer", name), "utf8"));
    for (const [n, t] of (json.tests ?? []).entries()) {
      let input = t.input;
      if (t.doubleEscaped)
        input = input.replace(/\\u([0-9a-fA-F]{4})/g, (_, h) => String.fromCharCode(parseInt(h, 16)));
      write(path.join(out, "tokenizer", name.replace(/\.test$/, "")), n, input);
    }
  }
  const dats = path.join(tests, "tree-construction");
  const walk = (dir) => {
    for (const name of fs.readdirSync(dir).sort()) {
      const p = path.join(dir, name);
      if (fs.statSync(p).isDirectory()) walk(p);
      else if (name.endsWith(".dat")) {
        const rel = path.relative(dats, p).replace(/\.dat$/, "");
        let n = 0;
        let data = null;
        for (const line of fs.readFileSync(p, "utf8").split("\n")) {
          if (line === "#data") data = [];
          else if (data && /^#(errors|new-errors|document-fragment|script-off|script-on|document)$/.test(line)) {
            write(path.join(out, "tree-construction", rel), n++, data.join("\n"));
            data = null;
          } else if (data) data.push(line);
        }
      }
    }
  };
  walk(dats);
  return files;
}

// Random texts from pieces of HTML that change how the rest reads.
const PIECES = [
  "<", ">", "/", "=", "\"", "'", " ", "\n", "\r\n", "\t", "a", "b=c", "x", "é", "🎉", "-", "!",
  "?", "&", "#", ";", "]", "<!DOCTYPE html>", "<!DOCTYPE", " PUBLIC \"a\"", " SYSTEM 'b'",
  "<html>", "</html>", "<head>", "</head>", "<body>", "</body>", "<p>", "</p>", "<div>",
  "</div>", "<li>", "<dd>", "<h1>", "</h2>", "<b>", "</b>", "<i>", "</i>", "<a href=x>", "</a>",
  "<nobr>", "<font color=red>", "<font>", "<button>", "<form>", "</form>", "<img>", "<br>",
  "</br>", "<image>", "<input type=hidden>", "<input>", "<hr>", "<table>", "</table>",
  "<caption>", "<colgroup>", "<col>", "<tbody>", "<tr>", "</tr>", "<td>", "</td>", "<th>",
  "<select>", "</select>", "<option>", "<optgroup>", "<template>", "</template>",
  "<frameset>", "</frameset>", "<frame>", "<noframes>", "</noframes>", "<svg>", "</svg>",
  "<svg/>", "<math>", "</math>", "<mi>", "</mi>", "<mglyph>", "<foreignObject>",
  "</foreignObject>", "<desc>", "<title>", "</title>", "<annotation-xml encoding=text/html>",
  "</annotation-xml>", "<g>", "</g>", "<script>", "</script>", "</script ", "<script type=module>",
  "<script type=\"text/template\">", "<script type=importmap>", "<style>", "</style>",
  "<textarea>", "</textarea>", "<plaintext>", "<xmp>", "</xmp>", "<iframe>", "</iframe>",
  "<noscript>", "</noscript>", "<noembed>", "<!--", "-->", "--!>", "<!-->", "<!--->",
  "<!--<script>", "<![CDATA[", "]]>", "<?x ", "<?xml ", "?>", "</>", "</ x>", "<!x>", "&amp;",
  "&amp", "&ampx", "&notin;", "&not", "&#x41;", "&#65", "&#;", "&#32;", " onclick=\"f(1)\"",
  " onclick=f()", " onclick='&quot;'", "<ruby>", "<rt>", "<applet>", "<object>", "<marquee>",
];

function random(work) {
  const cases = +(process.env.CASES || 20000);
  let seed = +(process.env.SEED || 1) >>> 0;
  // mulberry32
  const next = () => {
    seed = (seed + 0x6d2b79f5) >>> 0;
    let t = seed;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  const out = path.join(work, "random");
  fs.rmSync(out, { recursive: true, force: true });
  fs.mkdirSync(out, { recursive: true });
  const files = [];
  for (let n = 0; n < cases; n++) {
    const len = 1 + Math.floor(next() * 40);
    let text = "";
    for (let i = 0; i < len; i++) text += PIECES[Math.floor(next() * PIECES.length)];
    const f = path.join(out, `${n}.html`);
    fs.writeFileSync(f, text);
    files.push(f);
  }
  return files;
}

function prepare(work) {
  const files = collect(work);
  const regionsDir = path.join(work, "regions");
  fs.rmSync(regionsDir, { recursive: true, force: true });
  fs.mkdirSync(regionsDir, { recursive: true });
  const lines = files.map((f) => `Html\t${f}`);
  const regions = [];
  for (const file of files) {
    const { data, src } = readUtf8(file);
    const mine = [];
    regions.push(mine);
    if (src === null) continue;
    const { regions: rs } = analyze(src);
    const byte = byteOffsets(src);
    for (const [s, e, lang] of rs) {
      const f = path.join(regionsDir, `${lines.length}.txt`);
      fs.writeFileSync(f, data.subarray(byte[s], byte[e]));
      mine.push([byte[s], byte[e], lines.length]);
      lines.push(`${lang}\t${f}`);
    }
  }
  fs.writeFileSync(path.join(work, "files.txt"), lines.map((l) => l + "\n").join(""));
  fs.writeFileSync(path.join(work, "regions.json"), JSON.stringify(regions));
  console.log(`${files.length} documents, ${lines.length - files.length} scripts and event handlers`);
}

// Files where tergi and parse5 are known to differ, by the path under the
// work directory, with the reason. The comparison skips them.
const KNOWN = new Map([]);

// One line of context around a byte, with ⟦ where the difference starts.
function context(data, at) {
  const start = data.lastIndexOf(0x0a, at - 1) + 1;
  let end = data.indexOf(0x0a, at);
  if (end < 0) end = data.length;
  const before = data.subarray(start, at).toString("utf8");
  const after = data.subarray(at, end).toString("utf8");
  const line = data.subarray(0, at).filter((c) => c === 0x0a).length + 1;
  return `${line}: ${JSON.stringify(before.slice(-60))}⟦${JSON.stringify(after.slice(0, 40))}`;
}

function compare(work) {
  const lines = fs.readFileSync(path.join(work, "files.txt"), "utf8").split("\n").filter(Boolean);
  const regions = JSON.parse(fs.readFileSync(path.join(work, "regions.json"), "utf8"));
  const EXAMPLES = 8;
  const differences = new Map();
  let compared = 0, differing = 0, notUtf8 = 0, known = 0, select = 0, bytes = 0;
  regions.forEach((mine, n) => {
    const file = lines[n].split("\t")[1];
    const rel = path.relative(work, file);
    const { data, src } = readUtf8(file);
    if (src === null) {
      notUtf8++;
      return;
    }
    if (KNOWN.has(rel)) {
      known++;
      return;
    }
    const { kinds, regions: rs, select: stop } = analyze(src);
    const byte = byteOffsets(src);
    const exp = new Uint8Array(data.length);
    for (let i = 0; i < src.length; i++) exp.fill(kinds[i], byte[i], byte[i + 1]);
    const expIds = new Uint8Array(data.length);
    if (rs.length !== mine.length || rs.some(([s, e], k) => byte[s] !== mine[k][0] || byte[e] !== mine[k][1])) {
      console.log(`${rel}: parse5 finds other scripts than it did in prepare`);
      differing++;
      return;
    }
    for (const [s, e, k] of mine) {
      exp.fill(0, s, e);
      readTokens(path.join(work, "tokens", `${k}.tok`), data.length, s, exp, expIds);
    }
    const tokFile = path.join(work, "tokens", `${n}.tok`);
    if (!fs.existsSync(tokFile)) {
      console.log(`${rel}: tergi wrote no tokens for it`);
      differing++;
      return;
    }
    const { kinds: got, ids: gotIds } = readTokens(tokFile, data.length);
    const limit = stop === null ? data.length : byte[stop];
    if (stop !== null) select++;
    compared++;
    bytes += limit;
    for (let i = 0; i < limit; i++) {
      if (exp[i] !== got[i] || expIds[i] !== gotIds[i]) {
        differing++;
        const what = (k, id) => (KINDS[k] || "plain") + (id ? " (start)" : "");
        const key = `parse5=${what(exp[i], expIds[i])} tergi=${what(got[i], gotIds[i])}`;
        if (!differences.has(key)) differences.set(key, []);
        differences.get(key).push(`${rel}:${context(data, i)}`);
        break;
      }
    }
  });
  for (const [key, list] of [...differences].sort((a, b) => b[1].length - a[1].length)) {
    console.log(`${list.length} files where the first difference is ${key}`);
    for (const ex of list.slice(0, EXAMPLES)) console.log(`    ${ex}`);
  }
  console.log(
    `${regions.length} documents: ${compared} compared (${bytes} bytes), ${differing} differ, ` +
      `${select} compared up to a tag that parse5 drops in a select, ${known} known to differ, ` +
      `${notUtf8} not UTF-8`,
  );
  process.exit(differing ? 1 : 0);
}

const [mode, work] = process.argv.slice(2);
if (mode === "prepare") prepare(path.resolve(work));
else if (mode === "compare") compare(path.resolve(work));
else {
  console.error("usage: check.mjs prepare|compare <work>");
  process.exit(2);
}
