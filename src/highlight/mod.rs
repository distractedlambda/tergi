//! Syntax highlighting for diffs, in the background.
//!
//! Each language has a lexer of its own, written with Logos, and tokens
//! get their colors from what the lexer alone can tell. There is no
//! parser, so we can't tell which identifiers name functions or types.
//! Identifiers are marked as such instead, so that drawing can give each
//! name a color of its own, unless the user turns that off.
//!
//! We always lex the full text of each side of a diff, then pick out the
//! lines the diff shows. So multi-line strings and comments come out
//! right, and a lexer may look ahead across lines to decide what a token
//! is. Lines of a side whose text we don't have get no colors.

mod c;
mod cmake;
mod dockerfile;
mod elisp;
mod fish;
mod gitignore;
mod groovy;
mod html;
mod java;
mod javascript;
mod json;
mod kotlin;
mod llvm;
mod lua;
mod makefile;
mod markdown;
mod python;
mod racket;
mod rust;
mod scala;
mod sh;
mod shrubbery;
mod swift;
mod tex;
mod toml;
mod unicode;
mod verilog;
mod vhdl;
mod xml;
mod yaml;
mod zig;

use std::ops::Range;
use std::sync::Arc;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::git::diff::{DiffLine, Hunk, LineKind};
use crate::util::Generation;

/// What a token is, as far as its color goes. Themes give each kind a
/// color, or none to leave it plain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Comment,
    String,
    /// An escape inside a string, such as `\n`.
    Escape,
    Number,
    /// Named constants and literals such as `true`.
    Constant,
    Keyword,
    Type,
    Attribute,
    Lifetime,
    Operator,
    Punctuation,
    /// An identifier that gets no other color. Its color depends on its
    /// name, or it is plain text if the user turns that off.
    Identifier,
}

/// What some editors start a file in UTF-8 with.
const BYTE_ORDER_MARK: char = '\u{feff}';

/// The tokens of a text that get a color, in order, as byte ranges. Plain
/// text has none.
#[derive(Debug, Default)]
pub struct Tokens(Vec<(Range<usize>, Kind)>);

impl Tokens {
    /// Add a token after the last one. One that follows a token of the
    /// same kind with nothing between them is joined to it, except for
    /// identifiers. Each of those gets a color from its own name.
    fn push(&mut self, r: Range<usize>, kind: Kind) {
        if r.is_empty() {
            return;
        }
        if let Some((last, k)) = self.0.last_mut()
            && *k == kind
            && kind != Kind::Identifier
            && last.end == r.start
        {
            last.end = r.end;
            return;
        }
        self.0.push((r, kind));
    }

    /// Add tokens that can be out of order, in the order they start.
    fn push_sorted(&mut self, mut tokens: Vec<(Range<usize>, Kind)>) {
        sort(&mut tokens);
        for (r, kind) in tokens {
            self.push(r, kind);
        }
    }

    /// Each token, in order.
    pub fn iter(&self) -> impl Iterator<Item = (Range<usize>, Kind)> + '_ {
        self.0.iter().cloned()
    }
}

/// Sort tokens by where they start. Lexers call this instead of sorting
/// tokens themselves, because each `sort_by_key` in the code compiles the
/// whole sort again.
fn sort(tokens: &mut [(Range<usize>, Kind)]) {
    tokens.sort_by_key(|(r, _)| r.start);
}

/// The language that the info string of a fenced code block in Markdown
/// names, as in ```` ```rust ````.
pub fn language_for_info(info: &str) -> Option<Language> {
    markdown::for_info(info)
}

#[cfg(test)]
impl Tokens {
    /// Each token but the identifiers, as its text and kind. Most lexer
    /// tests are about the other tokens, and every identifier in them
    /// would make them hard to read.
    fn colored<'a>(&self, text: &'a str) -> Vec<(&'a str, Kind)> {
        self.0
            .iter()
            .filter(|(_, k)| *k != Kind::Identifier)
            .map(|(r, k)| (&text[r.clone()], *k))
            .collect()
    }

    /// The text of each identifier.
    fn identifiers<'a>(&self, text: &'a str) -> Vec<&'a str> {
        self.0
            .iter()
            .filter(|(_, k)| *k == Kind::Identifier)
            .map(|(r, _)| &text[r.clone()])
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    C,
    Cmake,
    Cpp,
    Dockerfile,
    /// An XML DTD, as in a `.dtd` file, which is an external subset.
    Dtd,
    EmacsLisp,
    Fish,
    Gitignore,
    Groovy,
    /// HipHop.js, which is JavaScript with synchronous reactive
    /// statements.
    HipHop,
    Html,
    Java,
    JavaScript,
    Json,
    Kotlin,
    /// LaTeX documents, and plain TeX, which reads the same way.
    Latex,
    /// LaTeX's packages and classes, which LaTeX reads with `@` as a
    /// letter.
    LatexPackage,
    LlvmIr,
    Lua,
    Makefile,
    Markdown,
    Python,
    Racket,
    Rhombus,
    Rust,
    Scala,
    Scribble,
    Shell,
    Swift,
    /// SystemVerilog, which is Verilog with more keywords.
    SystemVerilog,
    Toml,
    /// TypeScript, which is JavaScript with types.
    TypeScript,
    Verilog,
    Vhdl,
    Xml,
    Yaml,
    Zig,
}

impl Language {
    /// What the language is called, for people to read, as in tess's bar.
    pub fn name(self) -> &'static str {
        match self {
            Language::C => "C",
            Language::Cmake => "CMake",
            Language::Cpp => "C++",
            Language::Dockerfile => "Dockerfile",
            Language::Dtd => "DTD",
            Language::EmacsLisp => "Emacs Lisp",
            Language::Fish => "fish",
            Language::Gitignore => "gitignore",
            Language::Groovy => "Groovy",
            Language::HipHop => "HipHop.js",
            Language::Html => "HTML",
            Language::Java => "Java",
            Language::JavaScript => "JavaScript",
            Language::Json => "JSON",
            Language::Kotlin => "Kotlin",
            Language::Latex => "LaTeX",
            Language::LatexPackage => "LaTeX package",
            Language::LlvmIr => "LLVM IR",
            Language::Lua => "Lua",
            Language::Makefile => "Makefile",
            Language::Markdown => "Markdown",
            Language::Python => "Python",
            Language::Racket => "Racket",
            Language::Rhombus => "Rhombus",
            Language::Rust => "Rust",
            Language::Scala => "Scala",
            Language::Scribble => "Scribble",
            Language::Shell => "Shell",
            Language::Swift => "Swift",
            Language::SystemVerilog => "SystemVerilog",
            Language::Toml => "TOML",
            Language::TypeScript => "TypeScript",
            Language::Verilog => "Verilog",
            Language::Vhdl => "VHDL",
            Language::Xml => "XML",
            Language::Yaml => "YAML",
            Language::Zig => "Zig",
        }
    }

    /// The language that `name` names, whatever its case: a name that
    /// people give it in Markdown's code blocks, or a file extension, such
    /// as `rs` or `toml`.
    pub fn named(name: &str) -> Option<Language> {
        let name = name.to_ascii_lowercase();
        match name.as_str() {
            "javascript" => Some(Language::JavaScript),
            "kotlin" => Some(Language::Kotlin),
            "hiphop" => Some(Language::HipHop),
            "typescript" => Some(Language::TypeScript),
            "verilog" => Some(Language::Verilog),
            "systemverilog" => Some(Language::SystemVerilog),
            "llvm" => Some(Language::LlvmIr),
            "python" | "python3" => Some(Language::Python),
            "rust" => Some(Language::Rust),
            "racket" => Some(Language::Racket),
            "scribble" => Some(Language::Scribble),
            "rhombus" => Some(Language::Rhombus),
            "markdown" => Some(Language::Markdown),
            "shell" => Some(Language::Shell),
            "docker" => Some(Language::Dockerfile),
            "make" | "makefile" => Some(Language::Makefile),
            "elisp" | "emacs-lisp" => Some(Language::EmacsLisp),
            _ => Language::for_path(&format!("a.{name}")),
        }
    }

    /// The language of a file, from its name.
    pub fn for_path(path: &str) -> Option<Language> {
        let name = path.rsplit('/').next().unwrap_or(path);
        // Some tools keep TOML in files with names of their own.
        if matches!(name, "Cargo.lock" | "Pipfile" | "poetry.lock" | "uv.lock") {
            return Some(Language::Toml);
        }
        // configure_file templates such as `FooConfig.cmake.in` are
        // mostly CMake too.
        if name == "CMakeLists.txt" || name.ends_with(".cmake.in") {
            return Some(Language::Cmake);
        }
        if matches!(name, ".clang-format" | ".clang-tidy") {
            return Some(Language::Yaml);
        }
        // Luacheck's configuration is Lua.
        if name == ".luacheckrc" {
            return Some(Language::Lua);
        }
        // Emacs's init files, and the files that Cask and Eask read to
        // build packages.
        if matches!(name, ".emacs" | "_emacs" | ".gnus" | "Cask" | "Eask") {
            return Some(Language::EmacsLisp);
        }
        if matches!(name, "composer.lock" | "flake.lock" | "Pipfile.lock") {
            return Some(Language::Json);
        }
        // .NET's configuration files, MSBuild's filters of Visual Studio's
        // projects, and templates such as PHPUnit's `phpunit.xml.dist` and
        // Autotools' `foo.xml.in`.
        if [
            "app.config",
            "web.config",
            "packages.config",
            "nuget.config",
        ]
        .iter()
        .any(|n| name.eq_ignore_ascii_case(n))
            || [".vcxproj.filters", ".xml.dist", ".xml.in"]
                .iter()
                .any(|e| name.ends_with(e))
        {
            return Some(Language::Xml);
        }
        if matches!(
            name,
            "Dockerfile" | "Containerfile" | "dockerfile" | "containerfile"
        ) {
            return Some(Language::Dockerfile);
        }
        // Startup files of bash and other shells, and Arch Linux and
        // Alpine package builds, which are bash scripts.
        if matches!(
            name,
            ".bashrc"
                | ".bash_profile"
                | ".bash_login"
                | ".bash_logout"
                | ".bash_aliases"
                | ".profile"
                | "PKGBUILD"
                | "APKBUILD"
        ) {
            return Some(Language::Shell);
        }
        if name.ends_with(".hh.js") || name.ends_with(".hh.mjs") {
            return Some(Language::HipHop);
        }
        // The names that make looks for. The Linux kernel names its
        // makefiles `Kbuild`.
        if matches!(name, "Makefile" | "makefile" | "GNUmakefile" | "Kbuild") {
            return Some(Language::Makefile);
        }
        // Jenkins pipelines, and variants such as `Jenkinsfile.release`
        // and `deploy.Jenkinsfile`.
        if name == "Jenkinsfile" || name.starts_with("Jenkinsfile.") {
            return Some(Language::Groovy);
        }
        match name.rsplit_once('.')?.1 {
            "c" => Some(Language::C),
            // DTDs, and the sets of entities that they read, such as
            // DocBook's and XHTML's `.ent` files. An external entity that
            // holds content instead reads as content from its first tag.
            "dtd" | "ent" => Some(Language::Dtd),
            "el" => Some(Language::EmacsLisp),
            "fish" => Some(Language::Fish),
            "cmake" => Some(Language::Cmake),
            // Headers ending in `.h` can be C or C++. We read them as C++,
            // as Sublime Text does, so that `class` and `template` get
            // colors. In a C header, a name such as `new` then does too.
            "h" | "C" | "H" | "cc" | "cpp" | "cxx" | "c++" | "hh" | "hpp" | "hxx" | "h++"
            | "ipp" | "tpp" | "inl" | "cppm" | "ixx" | "ccm" | "cxxm" | "c++m" => {
                Some(Language::Cpp)
            }
            // `.gitignore`, and templates such as `Rust.gitignore`.
            "gitignore" => Some(Language::Gitignore),
            // Gradle's build scripts in its Groovy DSL, and the extensions
            // that the `groovy` command takes for scripts.
            "groovy" | "gvy" | "gy" | "gsh" | "gradle" | "Jenkinsfile" => Some(Language::Groovy),
            // Server-side includes, which Apache and nginx fill in, are in
            // HTML comments, so `.shtml` files are HTML too.
            "html" | "htm" | "shtml" => Some(Language::Html),
            "java" => Some(Language::Java),
            "js" | "mjs" | "cjs" => Some(Language::JavaScript),
            "json" | "jsonc" | "jsonl" | "ndjson" | "geojson" | "ipynb" | "webmanifest" => {
                Some(Language::Json)
            }
            // Scripts, such as `build.gradle.kts`, are Kotlin too.
            "kt" | "kts" => Some(Language::Kotlin),
            // LaTeX's kernel is in `.ltx` files, and docstrip's installers
            // in `.ins` files.
            "tex" | "ltx" | "latex" | "ins" => Some(Language::Latex),
            // Packages, classes, the options of classes such as
            // `size10.clo`, and the font definitions that NFSS reads.
            "sty" | "cls" | "clo" | "fd" => Some(Language::LatexPackage),
            "ll" => Some(Language::LlvmIr),
            // LuaRocks describes packages in Lua.
            "lua" | "rockspec" => Some(Language::Lua),
            "md" | "markdown" | "mdown" | "mkd" | "mkdn" | "mdwn" => Some(Language::Markdown),
            "mk" | "mak" | "make" => Some(Language::Makefile),
            "py" | "pyi" | "pyw" => Some(Language::Python),
            "rkt" | "rktl" | "rktd" => Some(Language::Racket),
            "rhm" => Some(Language::Rhombus),
            "rs" => Some(Language::Rust),
            // sbt and Mill builds, and worksheets and scripts in `.sc`
            // files, which older Mill builds use too. SuperCollider's
            // classes end in `.sc` as well, but they're rarer.
            "scala" | "sbt" | "sc" | "mill" => Some(Language::Scala),
            "scrbl" => Some(Language::Scribble),
            "sh" | "bash" => Some(Language::Shell),
            "swift" => Some(Language::Swift),
            "sv" | "svh" => Some(Language::SystemVerilog),
            "toml" => Some(Language::Toml),
            // Declaration files such as `index.d.ts` hold TypeScript too.
            // `.tsx` files hold JSX, which the lexer doesn't read.
            "ts" | "mts" | "cts" => Some(Language::TypeScript),
            // `.v` files can be Coq or Rocq too, so `language` reads them
            // first.
            "vh" => Some(Language::Verilog),
            // Quartus writes netlists to `.vho` files, and testbench
            // templates to `.vht` files.
            "vhd" | "vhdl" | "vho" | "vht" => Some(Language::Vhdl),
            // XML, and the formats built on it: schemas, stylesheets and
            // RELAX NG grammars, SVG, XHTML, feeds, WSDL, Apple's property
            // lists, entitlements, storyboards and xibs, Xcode's schemes
            // and workspaces, XAML, MSBuild's projects, props and targets,
            // Visual Studio's `.slnx` solutions, NuGet's specs, .NET's
            // resources, WiX's sources, includes and localizations, KML,
            // GPX, XUL, the `.ui` files of Qt Designer and GtkBuilder,
            // Glade's, IntelliJ's modules, XLIFF, Maven's `.pom` files,
            // JSP's tag libraries, Java Web Start's `.jnlp` files, RDF,
            // OPML, XSPF playlists, MusicXML, and TMX, which is both a
            // translation memory and a map of the Tiled editor.
            "xml" | "xsd" | "xsl" | "xslt" | "rng" | "svg" | "xhtml" | "rss" | "atom" | "wsdl"
            | "plist" | "entitlements" | "storyboard" | "xib" | "xcscheme" | "xcworkspacedata"
            | "xaml" | "axaml" | "csproj" | "vbproj" | "fsproj" | "vcxproj" | "proj" | "props"
            | "targets" | "slnx" | "nuspec" | "resx" | "wxs" | "wxi" | "wxl" | "kml" | "gpx"
            | "xul" | "ui" | "glade" | "iml" | "xlf" | "xliff" | "pom" | "tld" | "jnlp" | "rdf"
            | "opml" | "xspf" | "musicxml" | "tmx" => Some(Language::Xml),
            "yaml" | "yml" => Some(Language::Yaml),
            // `.zon` files, such as `build.zig.zon`, hold Zig values.
            "zig" | "zon" => Some(Language::Zig),
            // Such as `dev.Dockerfile`.
            ext if ext.eq_ignore_ascii_case("dockerfile")
                || ext.eq_ignore_ascii_case("containerfile") =>
            {
                Some(Language::Dockerfile)
            }
            // Variants such as `Dockerfile.dev`. `Dockerfile.dockerignore`
            // lists the files that the build of `Dockerfile` ignores.
            ext if (name.starts_with("Dockerfile.") || name.starts_with("Containerfile."))
                && ext != "dockerignore" =>
            {
                Some(Language::Dockerfile)
            }
            // Fragments of makefiles such as `Makefile.common` and the
            // kernel's `Kbuild.include`. Automake's `Makefile.am`, and the
            // `Makefile.in` that configure fills in, are mostly make's syntax
            // too. An extension that names another language comes first, as
            // in cargo-make's `Makefile.toml`.
            _ if ["Makefile.", "GNUmakefile.", "makefile.", "Kbuild."]
                .iter()
                .any(|p| name.starts_with(p)) =>
            {
                Some(Language::Makefile)
            }
            _ => None,
        }
    }

    /// The language of a script from its `#!` line, such as
    /// `#!/usr/bin/env python3`, `#!/bin/sh` or `#!/usr/bin/env racket`.
    pub fn for_shebang(line: &str) -> Option<Language> {
        fn base(path: &str) -> &str {
            path.rsplit('/').next().unwrap_or(path)
        }
        let mut words = line.strip_prefix("#!")?.split_whitespace();
        let mut program = base(words.next()?);
        // `env` finds the program on the PATH. Skip its options, such as
        // `-S`, and the variables it sets.
        if program == "env" {
            program = base(words.find(|w| !w.starts_with('-') && !w.contains('='))?);
        }
        match program {
            // The lexer follows bash, but the other shells in the sh
            // family read scripts in much the same way.
            "sh" | "bash" | "dash" | "ash" | "ksh" | "mksh" | "zsh" => {
                return Some(Language::Shell);
            }
            "fish" => return Some(Language::Fish),
            // Such as `#!/usr/bin/make -f`, which Debian's `rules` files
            // start with.
            "make" | "gmake" => return Some(Language::Makefile),
            "groovy" => return Some(Language::Groovy),
            // The `java` launcher runs a source file with a `#!` line.
            "java" => return Some(Language::Java),
            // Such as `#!/usr/bin/env -S emacs --script`.
            "emacs" => return Some(Language::EmacsLisp),
            // `kotlin` runs scripts such as `x.main.kts`, and kscript
            // runs Kotlin scripts too.
            "kotlin" | "kotlinc" | "kotlinc-jvm" | "kscript" => return Some(Language::Kotlin),
            "node" | "nodejs" => return Some(Language::JavaScript),
            // scala-cli runs scripts, and so do the `scala` command that
            // wraps it and Ammonite.
            "scala" | "scala-cli" | "amm" => return Some(Language::Scala),
            "swift" => return Some(Language::Swift),
            // Deno runs JavaScript too, which the TypeScript lexer reads
            // as well.
            "ts-node" | "ts-node-esm" | "tsx" | "deno" => return Some(Language::TypeScript),
            // A `#lang` line after the `#!` line can still pick Rhombus or
            // Scribble, as the Racket lexer reads it.
            "racket" | "racketcs" | "racketbc" | "gracket" | "gracket-text" => {
                return Some(Language::Racket);
            }
            // `uv run --script` runs a Python script with the packages
            // it lists at the top.
            "uv" => {
                let script = words.next() == Some("run") && words.any(|w| w == "--script");
                return script.then_some(Language::Python);
            }
            _ => {}
        }
        // Names such as `lua5.4`, `lua54` and `luajit-2.1`.
        if let Some(version) = program
            .strip_prefix("luajit")
            .map(|v| v.strip_prefix('-').unwrap_or(v))
            .or_else(|| program.strip_prefix("lua"))
        {
            return version
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'.')
                .then_some(Language::Lua);
        }
        // Names such as `python3.12`, `pypy3` and the free-threaded
        // `python3.13t`.
        let version = program
            .strip_prefix("python")
            .or_else(|| program.strip_prefix("pypy"))?;
        let version = version.strip_suffix('t').unwrap_or(version);
        version
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.')
            .then_some(Language::Python)
    }

    pub fn lex(self, text: &str) -> Tokens {
        let mut out = Tokens::default();
        // A byte order mark says how the file is encoded, and isn't part
        // of the text, so the lexers don't see it. Only shells and fish
        // read it as the start of the first word.
        let marked = match self {
            Language::Fish | Language::Shell => None,
            _ => text.strip_prefix(BYTE_ORDER_MARK),
        };
        let text = marked.unwrap_or(text);
        match self {
            Language::C | Language::Cpp => c::lex(text, self, &mut out),
            Language::Cmake => cmake::lex(text, &mut out),
            Language::Dockerfile => dockerfile::lex(text, &mut out),
            Language::Dtd | Language::Xml => xml::lex(text, self, &mut out),
            Language::EmacsLisp => elisp::lex(text, &mut out),
            Language::Fish => fish::lex(text, &mut out),
            Language::Gitignore => gitignore::lex(text, &mut out),
            Language::Groovy => groovy::lex(text, &mut out),
            Language::Html => html::lex(text, &mut out),
            Language::Java => java::lex(text, &mut out),
            Language::HipHop | Language::JavaScript | Language::TypeScript => {
                javascript::lex(text, self, &mut out);
            }
            Language::Json => json::lex(text, &mut out),
            Language::Kotlin => kotlin::lex(text, &mut out),
            Language::Latex | Language::LatexPackage => tex::lex(text, self, &mut out),
            Language::LlvmIr => llvm::lex(text, &mut out),
            Language::Lua => lua::lex(text, &mut out),
            Language::Makefile => makefile::lex(text, &mut out),
            Language::Markdown => markdown::lex(text, &mut out),
            Language::Python => python::lex(text, &mut out),
            Language::Racket | Language::Rhombus | Language::Scribble => {
                racket::lex(text, self, &mut out);
            }
            Language::Rust => rust::lex(text, &mut out),
            Language::Scala => scala::lex(text, &mut out),
            Language::Shell => sh::lex(text, &mut out),
            Language::Swift => swift::lex(text, &mut out),
            Language::SystemVerilog | Language::Verilog => verilog::lex(text, self, &mut out),
            Language::Toml => toml::lex(text, &mut out),
            Language::Vhdl => vhdl::lex(text, &mut out),
            Language::Yaml => yaml::lex(text, &mut out),
            Language::Zig => zig::lex(text, &mut out),
        }
        if marked.is_some() {
            for (r, _) in &mut out.0 {
                r.start += BYTE_ORDER_MARK.len_utf8();
                r.end += BYTE_ORDER_MARK.len_utf8();
            }
        }
        out
    }
}

/// Colored spans for one line, as byte ranges into the line text, in
/// order and without overlaps. Text outside them is plain.
pub type LineSpans = Vec<(u32, u32, Kind)>;

#[derive(Debug, Clone, Default)]
pub struct FileHighlight {
    /// Indexed by hunk, then by line within the hunk.
    pub lines: Vec<Vec<LineSpans>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    pub generation: u64,
    pub section: u8,
    pub file: usize,
}

pub struct Job {
    pub key: Key,
    pub path: String,
    pub hunks: Vec<Hunk>,
    pub old: Option<Arc<str>>,
    pub new: Option<Arc<str>>,
}

impl Job {
    /// How many bytes of text lexing the job reads.
    pub fn size(&self) -> usize {
        [&self.old, &self.new]
            .into_iter()
            .flatten()
            .map(|t| t.len())
            .sum()
    }
}

/// How many bytes of text drawing may lex in one frame, for files that
/// came on screen without their colors. Lexers read about 250 MB a
/// second, so this takes about 4 ms. Files that don't fit go to the
/// worker, and get their colors a frame or more later.
pub const DRAW_LEX_BYTES: usize = 1 << 20;

/// Highlight a job right away, on this thread. `None` means that no line
/// can get colors, because we have the text of neither side, or the file
/// isn't in a language we know.
pub fn highlight(job: &Job) -> Option<FileHighlight> {
    Some(highlight_job(lexer(job)?, job))
}

pub struct Highlighter {
    tx: UnboundedSender<Job>,
}

impl Highlighter {
    /// The returned future does the work. The caller should spawn it. It
    /// ends when the `Highlighter` is dropped. Jobs whose key has a
    /// generation that is no longer current in `files` are skipped.
    pub fn new(
        files: Generation,
        done: impl Fn(Key, FileHighlight) + Send + Sync + 'static,
    ) -> (Self, impl Future<Output = ()> + Send + 'static) {
        let (tx, rx) = unbounded_channel();
        let worker = worker(rx, files, Arc::new(done));
        (Highlighter { tx }, worker)
    }

    pub fn request(&self, job: Job) {
        let _ = self.tx.send(job);
    }
}

async fn worker(
    mut rx: UnboundedReceiver<Job>,
    files: Generation,
    done: Arc<dyn Fn(Key, FileHighlight) + Send + Sync>,
) {
    while let Some(job) = rx.recv().await {
        if !files.is_current(job.key.generation) {
            continue;
        }
        let Some(lang) = lexer(&job) else {
            continue;
        };
        let done = done.clone();
        crate::util::blocking(move || done(job.key, highlight_job(lang, &job))).await;
    }
}

/// The language to lex a job's texts in, or `None` when no line can get
/// colors.
fn lexer(job: &Job) -> Option<Language> {
    // Without the text of either side, no line gets colors.
    if job.old.is_none() && job.new.is_none() {
        return None;
    }
    language(job)
}

/// The language of a job's file, from its name or from either side's
/// text (`language_of`).
fn language(job: &Job) -> Option<Language> {
    let texts: Vec<&str> = [&job.new, &job.old]
        .into_iter()
        .flatten()
        .map(|t| &**t)
        .collect();
    language_of(&job.path, &texts)
}

/// The language of a file at `path`, from its name, or else from a `#!`
/// line at the top of one of `texts`, the versions of the file there are,
/// such as the two sides of a diff. Files ending in `.v` are Verilog when
/// one of them looks like Verilog, because Coq and Rocq files end in `.v`
/// too.
pub fn language_of(path: &str, texts: &[&str]) -> Option<Language> {
    Language::for_path(path)
        .or_else(|| {
            let verilog =
                path.ends_with(".v") && texts.iter().any(|t| verilog::looks_like_verilog(t));
            verilog.then_some(Language::Verilog)
        })
        .or_else(|| {
            texts
                .iter()
                .find_map(|t| Language::for_shebang(t.lines().next()?))
        })
}

/// The full text of one side of a diff, lexed.
struct Lexed<'a> {
    text: &'a str,
    tokens: Vec<(Range<usize>, Kind)>,
    /// Where each line starts, and then the end of the text.
    starts: Vec<usize>,
}

impl<'a> Lexed<'a> {
    fn new(lang: Language, text: &'a str) -> Self {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        if starts.last() != Some(&text.len()) {
            starts.push(text.len());
        }
        Lexed {
            text,
            tokens: lang.lex(text).0,
            starts,
        }
    }

    /// The line at `i`, counting from 0, without its newline, and the
    /// byte where it starts.
    fn line(&self, i: usize) -> Option<(usize, &'a str)> {
        let (&start, &next) = (self.starts.get(i)?, self.starts.get(i + 1)?);
        let line = &self.text[start..next];
        Some((start, line.strip_suffix('\n').unwrap_or(line)))
    }

    /// The spans of the tokens in `start..end`, from `start` on.
    fn spans(&self, start: usize, end: usize) -> LineSpans {
        // Tokens don't overlap, so their ends are in order too. A token
        // can cover several lines, so the first one here can start
        // before the line.
        let first = self.tokens.partition_point(|(r, _)| r.end <= start);
        let mut spans = Vec::new();
        for (r, kind) in &self.tokens[first..] {
            if r.start >= end {
                break;
            }
            let (s, e) = (r.start.max(start), r.end.min(end));
            if s < e {
                spans.push(((s - start) as u32, (e - start) as u32, *kind));
            }
        }
        spans
    }

    /// The colors of the line numbered `no`, counting from 1. The texts
    /// have every line of the diff at its number (`diff::file_texts`).
    fn colors(&self, no: Option<u32>) -> Option<LineSpans> {
        let (start, line) = self.line((no? as usize).checked_sub(1)?)?;
        Some(self.spans(start, start + line.len()))
    }
}

/// Lex `text` and split its tokens up by line, for tests. Each line's
/// spans leave out its newline.
#[cfg(test)]
fn highlight_text(lang: Language, text: &str) -> Vec<LineSpans> {
    let lexed = Lexed::new(lang, text);
    (0..lexed.starts.len() - 1)
        .filter_map(|i| lexed.line(i))
        .map(|(start, line)| lexed.spans(start, start + line.len()))
        .collect()
}

/// Lex the full text of each side, and pick out the lines the diff shows
/// by their line numbers. Lines of a side whose text we don't have get no
/// colors.
fn highlight_job(lang: Language, job: &Job) -> FileHighlight {
    let old = job.old.as_deref().map(|t| Lexed::new(lang, t));
    let new = job.new.as_deref().map(|t| Lexed::new(lang, t));
    let from_old = |l: &DiffLine| old.as_ref()?.colors(l.old_no);
    let from_new = |l: &DiffLine| new.as_ref()?.colors(l.new_no);
    let lines = job.hunks.iter().map(|hunk| {
        hunk.lines
            .iter()
            .map(|l| {
                match l.kind {
                    LineKind::Del => from_old(l),
                    LineKind::Add => from_new(l),
                    // Prefer the new side for context, which is what's on
                    // disk.
                    LineKind::Context => from_new(l).or_else(|| from_old(l)),
                }
                .unwrap_or_default()
            })
            .collect()
    });
    FileHighlight {
        lines: lines.collect(),
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::terdiff::diff::diff_texts;

    const PATHS: &[&str] = &[
        "a.c",
        "CMakeLists.txt",
        "a.cpp",
        "Dockerfile",
        "a.el",
        "a.fish",
        ".gitignore",
        "a.groovy",
        "a.html",
        "a.java",
        "a.js",
        "a.hh.js",
        "a.ts",
        "a.json",
        "a.kt",
        "a.tex",
        "a.sty",
        "a.ll",
        "a.lua",
        "Makefile",
        "a.md",
        "a.py",
        "a.rkt",
        "a.rhm",
        "a.rs",
        "a.scala",
        "a.scrbl",
        "a.sh",
        "a.swift",
        "a.sv",
        "a.toml",
        "a.vh",
        "a.vhd",
        "a.xml",
        "a.dtd",
        "a.yaml",
        "a.zig",
    ];

    /// A line made of pieces that start or end strings, comments and
    /// @-forms in some language, along with tabs, wide characters and a
    /// stray carriage return.
    fn line() -> impl Strategy<Value = String> {
        let mut pieces = vec![
            "x", "fn", " ", "\t", "\"", "'", "`", "```", "\"\"\"", "//", "/*", "*/", "#", "<!--",
            "-->", "<a>", "{", "}", "(", ")", "\\", "$x", "=", ";", "0x1F", "r#\"", "\"#", "- ",
            "b'", "'a'", "中", "👍", "e\u{301}", "\r", "#|", "|#", "#;", ";", "|", "#\\", "#<<",
            "1/2", "#:", "@", "@;", "@foo", "[", "]", "|{", "}|", "|<{", "}>|", "|<@",
        ];
        // Pieces of shrubbery notation.
        pieces.extend([
            "#//", "~kw", "#{", "~#{", "«", "»", ":", "-1", "1.", "x.y", ",", "  ", "@//", "a:",
        ]);
        // Pieces of C and C++, such as directives and raw strings.
        pieces.extend([
            "#if 0", "#if", "#else", "#endif", "#include", "<a.h>", "#error", "%:", "R\"x(",
            ")x\"", "R\"(", ")\"", "1'0", "[[", "\\ ", "u8'", "defined",
        ]);
        // Pieces of TOML, such as table headers, multi-line strings and
        // dates.
        pieces.extend([
            "[[", "]]", "'''", "\"\"\"\"", "a.b", "1979", "-05-27", "T", "07:32", "Z", "+inf",
            "true =", "\\e",
        ]);
        // Pieces of Markdown, such as containers, fences, links and HTML.
        pieces.extend([
            "> ",
            "- ",
            "* ",
            "1. ",
            "2) ",
            "    ",
            "   ",
            "~~~",
            "---",
            "===",
            "***",
            "# ",
            "|",
            "|-|",
            "| --- |",
            "[a]",
            "(b)",
            "](",
            "[a]: ",
            "![",
            "<div>",
            "</div>",
            "<pre>",
            "<a href=\"x\">",
            "<http://x>",
            "&amp;",
            "[ ] ",
            "```rust",
            "```md",
            "<?",
            "?>",
        ]);
        // Pieces of CMake, such as brackets, variable references and
        // generator expressions.
        pieces.extend([
            "if(", "endif()", "AND", "#[[", "]]", "[=[", "]=]", "${", "$ENV{", "$<", ">", "\\;",
            "$(x)", "a\"b c\"",
        ]);
        // Pieces of YAML, such as indicators, block scalar headers and
        // document markers.
        pieces.extend([
            "a: ", "- ", "? ", ": ", "|", ">-", "|2+", "---", "...", "&a", "*a", "!!str", "!<x>",
            "%YAML", "''", "{a: b}", "[a, b]", ".inf", "~", "  ", "    ",
        ]);
        // Pieces of JavaScript, such as template literals and regular
        // expressions.
        pieces.extend([
            "`a${", "}b`", "/a/g", "[/]", "x /", "?.", "=>", "if (", ")", "@x", "#!", "#p",
            "\\u{41}", "of", "import", "from", "'a'",
        ]);
        // Pieces of TypeScript, such as its own words, type arguments
        // and the `!` after an operand.
        pieces.extend([
            "type ",
            "interface ",
            "readonly ",
            "private ",
            "declare ",
            "module ",
            "global {",
            " as ",
            " is ",
            "keyof ",
            "<T>",
            "> {",
            "x!",
            "! /",
        ]);
        // Pieces of Java, such as text blocks, annotations and
        // contextual keywords.
        pieces.extend([
            "\"\"\"",
            "\"\"\"\n",
            "@A ",
            "@interface ",
            "var ",
            "record ",
            "yield ",
            "sealed ",
            "non-sealed ",
            "permits ",
            "case ",
            " when ",
            "->",
            "module a {",
            "requires ",
            "\\u0041",
            "0x1.8p3",
        ]);
        // Pieces of Groovy, such as GStrings, slashy strings and the
        // words that are only sometimes keywords.
        pieces.extend([
            "\"$a.b", "${", "/a/", "$/", "/$", "$$", "'''", "\\/", "x /", "in ", " as ", "def ",
            "val ", "trait ", "?.", "*.", ".&", ".@", "?[", "!in ", "1G", "class: ",
        ]);
        // Pieces of Kotlin, such as templates, raw strings, labels and
        // soft keywords.
        pieces.extend([
            "${",
            "$$\"",
            "\"\"\"",
            "/*",
            "loop@ ",
            "return@",
            "@file:",
            "data class ",
            "val x: Int get() ",
            "private set",
            " by ",
            "constructor(",
            "context(",
            "?.",
            "!in ",
            "`a b`",
            "1uL",
        ]);
        // Pieces of HipHop.js, such as statements, their JavaScript
        // blocks and `${`.
        pieces.extend([
            "hiphop ",
            "module() ",
            "fork ",
            "} par {",
            "emit S(",
            "await (",
            "S.now",
            "pragma {",
            "async (S) {",
            "} kill {",
            "${",
            "do {",
            "} every (",
            "L: ",
            "break L",
        ]);
        // Pieces of JSON, such as keys and escapes.
        pieces.extend([
            "\"a\": ", "\"a\"", "\\u00e9", "-1.5e3", "01", "null", "[1, 2]",
        ]);
        // Pieces of Zig, such as multiline strings and builtins.
        pieces.extend(["\\\\", "@import", "@\"", "///", ".*", ".?", "0x1p-2"]);
        // Pieces of LLVM IR, such as names, labels and fields.
        pieces.extend([
            "%x", "@\"a", "!0", "!dbg", "entry:", "\"a\":", "line: ", "i32", "cc10", "-0x1.p2",
            "+nan(0x", "#0", "\\0A",
        ]);
        // Pieces of Lua, such as long brackets, escapes that go on to the
        // next line, attributes and `global`.
        pieces.extend([
            "--[[",
            "--[==[",
            "]]",
            "]==]",
            "[=[",
            "]=]",
            "--",
            "\\z",
            "\\\n",
            "\\u{7F}",
            "\\255",
            "local ",
            "<const>",
            "global ",
            "global function",
            "...",
            "::a::",
            "0x1p-2",
            "1ULL",
        ]);
        // Pieces of Python, such as f-strings and soft keywords.
        pieces.extend([
            "f\"",
            "rb'",
            "'''",
            "{x!r:>{w}}",
            "{{",
            "}}",
            "\\N{DASH}",
            "match ",
            "case ",
            "type X",
            ":",
            "@",
            "lazy import",
            "...",
            "1j",
            "\\",
        ]);
        // Pieces of shell scripts, such as here-documents, expansions and
        // the words that only mean something in some places.
        pieces.extend([
            "<<EOF",
            "<<-'E'",
            "EOF",
            "\tE",
            "$(",
            "${x:-",
            "$((",
            "((",
            "))",
            "$'",
            "$\"",
            "`",
            "case x in",
            "a)",
            ";;",
            "esac",
            "[[",
            "]]",
            "=~",
            "for i in",
            "do",
            "done",
            "if",
            "then",
            "fi",
            "a=",
            "a[1]=",
            "=(",
            "2>&1",
            "<(",
            "@(",
            "{",
            "}",
            "${ ",
            "\\",
        ]);
        // Pieces of fish scripts, such as blocks, slices, command
        // substitutions and the words that only mean something in some
        // places.
        pieces.extend([
            "begin",
            "end",
            "else if",
            "switch x",
            "case",
            "and ",
            "or ",
            "not ",
            "function f",
            "set -l x",
            "--help",
            "$x[1..-1]",
            "$$x",
            "(",
            ")",
            "$(",
            "{a,b}",
            "{",
            "}",
            "&|",
            ">?",
            "&>",
            "2>&1",
            ">&-",
            "a=b",
            "\\x41",
            "time ",
            "command ",
        ]);
        // Pieces of Dockerfiles, such as instructions, flags, the JSON form
        // of commands and here-documents.
        pieces.extend([
            "FROM ",
            "RUN ",
            "CMD ",
            "COPY ",
            "ENV ",
            "ARG ",
            "LABEL ",
            "ONBUILD ",
            "HEALTHCHECK CMD ",
            "SHELL [\"cmd\"]",
            " AS ",
            "--mount=",
            "--from=",
            "[\"a\", ",
            "\"]",
            "<<EOF",
            "<<-\"EOF\"",
            "EOF",
            "#!/usr/bin/env python3",
            "a=b",
            "${a:-b}",
            "# escape=`",
            "# syntax=x",
        ]);
        // Pieces of Swift, such as raw strings, interpolations, regex
        // literals and the words that are only keywords in some places.
        pieces.extend([
            "#\"",
            "\"#",
            "##\"",
            "\\(",
            "\\#(",
            "#/",
            "/#",
            "x = /a/",
            "var x: Int {",
            " get set ",
            "didSet",
            "some ",
            "override func",
            "f(for: x)",
            "@objc",
            "#selector",
            "<#a#>",
            "“",
        ]);
        // Pieces of Scala, such as interpolations, quotes, XML and soft
        // keywords.
        pieces.extend([
            "s\"",
            "s\"\"\"",
            "$x",
            "${",
            "$$",
            "'a'",
            "'{",
            "'x",
            "'''",
            "`a`",
            "foo_+",
            " <a ",
            "</a>",
            "/>",
            "<!--",
            "&amp;",
            "@a ",
            "x @ ",
            "\nend f",
            "using ",
            "inline ",
            "extension (",
            " derives ",
            " as ",
            "1.0f",
        ]);
        // Pieces of Verilog and SystemVerilog, such as numbers with bases,
        // directives, macro strings and attributes.
        pieces.extend([
            "8'hFF",
            "'h",
            " 3e+2",
            "'1",
            "'{",
            "1.5ns",
            "1step",
            "`define X ",
            "`X",
            "`\"",
            "`\\`\"",
            "``",
            "`include <a.vh>",
            "`begin_keywords \"1364-1995\"",
            "`end_keywords",
            "(* keep *)",
            "(*",
            "*)",
            "@(*)",
            "$display",
            "\\esc ",
            ":/",
            "logic",
            "bit",
            "endmodule",
        ]);
        // Pieces of VHDL, such as bit strings, based literals, character
        // literals and ticks, and tool directives.
        pieces.extend([
            "x\"F\"",
            "12UX\"F_F\"",
            "D%9%",
            "16#FF#",
            "2:1:",
            "e-1",
            "'a'",
            "x'length",
            "''",
            "\\a\\",
            "\\\\",
            "--",
            "`if",
            "%",
            "<<<<",
            "NULL",
            "é",
            "\u{a0}",
        ]);
        // Pieces of Emacs Lisp, such as characters, escapes and the
        // syntax after `#`.
        pieces.extend([
            "?a", "?\\", "\\C-", "\\N{", "\\M-", "#@", "#@00", "#@3 ", "#x", "#24r", "#1=", "#1#",
            "#s(", "#^[", "#&", "#:", "#_", ",@", ". ", ":k", "nil", "1.e+INF",
        ]);
        // Pieces of XML, such as tags, references, declarations of DTDs
        // and conditional sections.
        pieces.extend([
            "<a",
            "</a",
            "<a:b ",
            " x='1'",
            "=\"",
            "/>",
            ">",
            "&amp;",
            "&#x41;",
            "&#9;",
            "&",
            "<![CDATA[",
            "]]>",
            "<?xml version=\"1.0\"?>",
            "<?xml ",
            "<?pi ",
            "?>",
            "<!DOCTYPE a [",
            "<!DOCTYPE a SYSTEM 'a.dtd'>",
            "]>",
            "<!ELEMENT a (#PCDATA|b)*>",
            "<!ELEMENT ",
            "<!ATTLIST a b CDATA #IMPLIED>",
            "<!ATTLIST ",
            " ID ",
            " NOTATION (",
            " #FIXED ",
            "<!ENTITY % e 'IGNORE'>",
            "<!ENTITY ",
            " SYSTEM ",
            " NDATA ",
            "%e;",
            "% ",
            "<![%e;[",
            "<![IGNORE[",
            "<![INCLUDE[",
            "<!NOTATION ",
            "<![",
            "\u{FEFF}",
            "·",
            "\u{301}",
            "𐀀",
        ]);
        // Pieces of Makefiles, such as rules, recipes, references,
        // conditionals and the lines that only some state makes special.
        pieces.extend([
            "a: b",
            "a:: b",
            "&:",
            " | ",
            "\t@",
            "\t-",
            "$(a)",
            "${a}",
            "$@",
            "$$",
            "$(a:.c=.o)",
            "$(foreach v,a b,$(v))",
            "$(shell echo $$x)",
            "$(if a,b,c)",
            "$(",
            "$($(a)_b)",
            " = ",
            " := ",
            " ::= ",
            " += ",
            " ?= ",
            " != ",
            "export ",
            "override ",
            "define a",
            "endef",
            "ifeq (a,b)",
            "ifdef a",
            "else",
            "endif",
            "include a.mk",
            ".PHONY:",
            ".ONESHELL:",
            ".RECIPEPREFIX = >",
            "SHELL = python3",
            "\\;",
            "\\#",
            "\\",
            "%.o: %.c",
        ]);
        // Pieces of HTML, such as tags whose text the tokenizer reads in
        // other states, foreign content, comments with odd ends,
        // character references and scripts.
        pieces.extend([
            "<!DOCTYPE html>",
            "<!doctype html PUBLIC \"-//W3C//DTD\" 'x'>",
            "<html>",
            "<p class=a id=\"b\" hidden>",
            "</p>",
            "<br/>",
            "<a href='x&amp;y' onclick=\"f(1)\">",
            "<a =b c==d e/f>",
            "</a b>",
            "</>",
            "</ x>",
            "<!-->",
            "<!--->",
            "<!-- a -->",
            "--!>",
            "<!--<!--",
            "<!x>",
            "<?php ",
            "?>",
            "<?xml?>",
            "<![CDATA[",
            "]]>",
            "&amp;",
            "&amp",
            "&notin;",
            "&#x41;",
            "&#;",
            "<title>",
            "</title>",
            "<textarea>",
            "<style>",
            "</style>",
            "<script>",
            "<script type=module>",
            "<script type=\"importmap\">",
            "<script type=text/template>",
            "</script>",
            "<!--<script>",
            "</script ",
            "<plaintext>",
            "<svg>",
            "</svg>",
            "<math><mi>",
            "<foreignObject>",
            "<annotation-xml encoding=text/html>",
            "<table><tr><td>",
            "<select>",
            "<template>",
            "<frameset>",
            "<noframes>",
            "<iframe>",
            "<xmp>",
        ]);
        // Pieces of TeX and LaTeX, such as control sequences, `^^`
        // sequences, text that LaTeX reads verbatim, and the commands that
        // change the categories of characters.
        pieces.extend([
            "\\",
            "\\foo",
            "\\@",
            "\\a@b",
            "%",
            "^^M",
            "^^5c",
            "^^^^00e9",
            "^^",
            "#1",
            "##",
            "$",
            "&",
            "~",
            "\\verb|",
            "\\verb*",
            "\\begin{verbatim}",
            "\\end{verbatim}",
            "\\begin{comment}",
            "\\end{comment}",
            "\\begin{lstlisting}[language=Python]",
            "\\end{lstlisting}",
            "\\begin{minted}{rust}",
            "\\end{minted}",
            "\\begin{Verbatim}",
            "\\end{Verbatim}",
            "\\begin{filecontents}{a}",
            "\\end{filecontents}",
            "\\makeatletter",
            "\\makeatother",
            "\\ExplSyntaxOn",
            "\\ExplSyntaxOff",
            "\\cs_new:Npn",
            "\\catcode`\\%=12 ",
            "\\catcode`\\{=12 ",
            "\\catcode 92=12 ",
            "\\url{",
            "\\href{",
            "\\lstinline|",
            "\\mintinline{python}{",
            "\\begingroup",
            "\\endgroup",
            "\\def\\verb",
            "\\let\\a",
        ]);
        // Pieces of gitignore patterns.
        pieces.extend(["!", "**/", "?", "[!a-]", "[[:alpha:]]", "\\#"]);
        // Lines that choose how the rest of a Racket file is read.
        pieces.extend([
            "#lang at-exp racket",
            "#lang scribble/manual",
            "#lang rhombus",
            "#lang rhombus/scribble/manual",
            "#lang my/lang",
        ]);
        let piece = prop::sample::select(pieces);
        prop::collection::vec(piece, 0..8).prop_map(|p| p.concat())
    }

    /// Lines picked from a small pool, so that two texts share some, each
    /// ending in LF or CRLF, and maybe without a final newline.
    fn text(pool: Vec<String>) -> impl Strategy<Value = String> {
        let n = pool.len();
        (
            prop::collection::vec((0..n, any::<bool>()), 0..20),
            any::<bool>(),
        )
            .prop_map(move |(lines, eol)| {
                let mut s = String::new();
                for (i, &(k, crlf)) in lines.iter().enumerate() {
                    s.push_str(&pool[k]);
                    if i + 1 < lines.len() || eol {
                        s.push_str(if crlf { "\r\n" } else { "\n" });
                    }
                }
                s
            })
    }

    fn texts() -> impl Strategy<Value = (String, String)> {
        prop::collection::vec(line(), 1..6).prop_flat_map(|pool| (text(pool.clone()), text(pool)))
    }

    /// The spans of a line must be in order, not overlap, not be empty,
    /// and stay inside the line. Every span must start and end on a
    /// character boundary.
    fn check_spans(line: &str, spans: &LineSpans) -> Result<(), TestCaseError> {
        let mut pos = 0;
        for &(s, e, _) in spans {
            prop_assert!(pos <= s, "overlap in {line:?}: {spans:?}");
            prop_assert!(s < e, "empty span in {line:?}: {spans:?}");
            prop_assert!(e as usize <= line.len(), "{line:?}: {spans:?}");
            prop_assert!(
                line.is_char_boundary(s as usize) && line.is_char_boundary(e as usize),
                "span inside a character of {line:?}: {spans:?}"
            );
            pos = e;
        }
        Ok(())
    }

    fn job(path: &str, hunks: &[Hunk], old: Option<&str>, new: Option<&str>) -> Job {
        Job {
            key: Key {
                generation: 0,
                section: 0,
                file: 0,
            },
            path: path.to_string(),
            hunks: hunks.to_vec(),
            old: old.map(Arc::from),
            new: new.map(Arc::from),
        }
    }

    #[test]
    fn a_byte_order_mark_is_not_part_of_the_first_line() {
        use Kind::*;
        let first = |lang: Language, text: &str| {
            let text = format!("\u{feff}{text}");
            let (r, kind) = lang.lex(&text).0.swap_remove(0);
            (text[r].to_string(), kind)
        };
        let include = Language::C.lex("#include <a>\n").0[0].1;
        for (lang, text, want, kind) in [
            (Language::C, "#include <a>\n", "#include", include),
            (Language::Kotlin, "import a.b\n", "import", Keyword),
            (Language::Toml, "a = 1\n", "a", Identifier),
            (Language::Toml, "[a]\n", "[a]", Attribute),
            (Language::Lua, "# a\nx", "# a", Comment),
            (Language::Markdown, "# A\n", "# A", Keyword),
            (Language::Gitignore, "#a\n", "#a", Comment),
            (Language::EmacsLisp, "a b", "a", Identifier),
            (Language::Xml, "<a/>", "<", Punctuation),
        ] {
            assert_eq!(first(lang, text), (want.into(), kind), "{lang:?}");
        }
        for lang in [
            Language::JavaScript,
            Language::TypeScript,
            Language::Kotlin,
            Language::Rust,
            Language::Scala,
            Language::Swift,
        ] {
            let want = ("#!/usr/bin/env a".into(), Comment);
            assert_eq!(first(lang, "#!/usr/bin/env a\nb\n"), want, "{lang:?}");
        }
        // Anywhere else it's a character like any other.
        assert!(Language::Markdown.lex("a\n\n\u{feff}# A\n").0.is_empty());
        // A shell reads it as part of the first word.
        let text = "\u{feff}if a\n";
        assert!(
            Language::Shell
                .lex(text)
                .0
                .iter()
                .all(|(_, k)| *k != Keyword)
        );
    }

    #[test]
    fn finds_languages_by_extension() {
        assert_eq!(Language::for_path("src/main.rs"), Some(Language::Rust));
        assert_eq!(Language::for_path("info.rkt"), Some(Language::Racket));
        assert_eq!(Language::for_path("doc.scrbl"), Some(Language::Scribble));
        assert_eq!(Language::for_path("main.rhm"), Some(Language::Rhombus));
        assert_eq!(Language::for_path("lib/a.c"), Some(Language::C));
        assert_eq!(Language::for_path("lisp/a.el"), Some(Language::EmacsLisp));
        assert_eq!(
            Language::for_path("x/.dir-locals.el"),
            Some(Language::EmacsLisp)
        );
        assert_eq!(Language::for_path("~/.emacs"), Some(Language::EmacsLisp));
        assert_eq!(Language::for_path("Cask"), Some(Language::EmacsLisp));
        assert_eq!(Language::for_path("a.elc"), None);
        assert_eq!(Language::for_path("a.h"), Some(Language::Cpp));
        assert_eq!(Language::for_path("a.cpp"), Some(Language::Cpp));
        assert_eq!(Language::for_path("Cargo.toml"), Some(Language::Toml));
        assert_eq!(Language::for_path("x/Cargo.lock"), Some(Language::Toml));
        assert_eq!(Language::for_path(".gitignore"), Some(Language::Gitignore));
        assert_eq!(
            Language::for_path("t/Rust.gitignore"),
            Some(Language::Gitignore)
        );
        assert_eq!(
            Language::for_path("x/CMakeLists.txt"),
            Some(Language::Cmake)
        );
        assert_eq!(Language::for_path("a.cmake"), Some(Language::Cmake));
        assert_eq!(
            Language::for_path("FooConfig.cmake.in"),
            Some(Language::Cmake)
        );
        assert_eq!(Language::for_path("a/b.yml"), Some(Language::Yaml));
        assert_eq!(Language::for_path("a.js"), Some(Language::JavaScript));
        assert_eq!(Language::for_path("a.mjs"), Some(Language::JavaScript));
        assert_eq!(Language::for_path("abro.hh.js"), Some(Language::HipHop));
        assert_eq!(Language::for_path("x/prog.hh.mjs"), Some(Language::HipHop));
        assert_eq!(Language::for_path("hh.js"), Some(Language::JavaScript));
        assert_eq!(Language::for_path("a/b.groovy"), Some(Language::Groovy));
        assert_eq!(Language::for_path("build.gradle"), Some(Language::Groovy));
        assert_eq!(
            Language::for_path("build.gradle.kts"),
            Some(Language::Kotlin)
        );
        assert_eq!(Language::for_path("x/Jenkinsfile"), Some(Language::Groovy));
        assert_eq!(
            Language::for_path("Jenkinsfile.release"),
            Some(Language::Groovy)
        );
        assert_eq!(
            Language::for_path("ci/deploy.Jenkinsfile"),
            Some(Language::Groovy)
        );
        assert_eq!(Language::for_path("a.gsh"), Some(Language::Groovy));
        assert_eq!(Language::for_path("a/index.html"), Some(Language::Html));
        assert_eq!(Language::for_path("x/a.htm"), Some(Language::Html));
        assert_eq!(Language::for_path("ssi/a.shtml"), Some(Language::Html));
        assert_eq!(Language::for_path("a.xhtml"), Some(Language::Xml));
        assert_eq!(Language::for_path("html.rs"), Some(Language::Rust));
        assert_eq!(Language::for_path("a/B.java"), Some(Language::Java));
        assert_eq!(
            Language::for_path("src/module-info.java"),
            Some(Language::Java)
        );
        assert_eq!(Language::for_path("a/B.kt"), Some(Language::Kotlin));
        assert_eq!(Language::for_path("paper/main.tex"), Some(Language::Latex));
        assert_eq!(Language::for_path("base/latex.ltx"), Some(Language::Latex));
        assert_eq!(Language::for_path("x/a.ins"), Some(Language::Latex));
        assert_eq!(Language::for_path("a.sty"), Some(Language::LatexPackage));
        assert_eq!(Language::for_path("x/b.cls"), Some(Language::LatexPackage));
        assert_eq!(
            Language::for_path("size10.clo"),
            Some(Language::LatexPackage)
        );
        assert_eq!(Language::for_path("t1cmr.fd"), Some(Language::LatexPackage));
        assert_eq!(Language::for_path("a.dtx"), None);
        assert_eq!(
            Language::for_path("x/build.gradle.kts"),
            Some(Language::Kotlin)
        );
        assert_eq!(Language::for_path("a.ts"), Some(Language::TypeScript));
        assert_eq!(
            Language::for_path("x/index.d.ts"),
            Some(Language::TypeScript)
        );
        assert_eq!(Language::for_path("a.mts"), Some(Language::TypeScript));
        assert_eq!(Language::for_path("a.cts"), Some(Language::TypeScript));
        assert_eq!(Language::for_path("a.tsx"), None);
        assert_eq!(Language::for_path("a.hh"), Some(Language::Cpp));
        assert_eq!(Language::for_path(".clang-format"), Some(Language::Yaml));
        assert_eq!(Language::for_path("a/b.json"), Some(Language::Json));
        assert_eq!(Language::for_path("tsconfig.jsonc"), Some(Language::Json));
        assert_eq!(Language::for_path("x/flake.lock"), Some(Language::Json));
        assert_eq!(Language::for_path("src/a.zig"), Some(Language::Zig));
        assert_eq!(Language::for_path("build.zig.zon"), Some(Language::Zig));
        assert_eq!(Language::for_path("test/a.ll"), Some(Language::LlvmIr));
        assert_eq!(Language::for_path("lua/init.lua"), Some(Language::Lua));
        assert_eq!(Language::for_path("a-1.0-1.rockspec"), Some(Language::Lua));
        assert_eq!(Language::for_path(".luacheckrc"), Some(Language::Lua));
        assert_eq!(Language::for_path("a/b.py"), Some(Language::Python));
        assert_eq!(Language::for_path("src/A.scala"), Some(Language::Scala));
        assert_eq!(Language::for_path("build.sbt"), Some(Language::Scala));
        assert_eq!(Language::for_path("build.sc"), Some(Language::Scala));
        assert_eq!(Language::for_path("build.mill"), Some(Language::Scala));
        assert_eq!(Language::for_path("Sources/a.swift"), Some(Language::Swift));
        assert_eq!(Language::for_path("Package.swift"), Some(Language::Swift));
        assert_eq!(Language::for_path("a.pyi"), Some(Language::Python));
        assert_eq!(Language::for_path("x/a.sh"), Some(Language::Shell));
        assert_eq!(Language::for_path("a.bash"), Some(Language::Shell));
        assert_eq!(Language::for_path("~/.bashrc"), Some(Language::Shell));
        assert_eq!(Language::for_path("x/PKGBUILD"), Some(Language::Shell));
        assert_eq!(
            Language::for_path("~/.config/fish/config.fish"),
            Some(Language::Fish)
        );
        assert_eq!(
            Language::for_path("x/Dockerfile"),
            Some(Language::Dockerfile)
        );
        assert_eq!(
            Language::for_path("Containerfile"),
            Some(Language::Dockerfile)
        );
        assert_eq!(
            Language::for_path("Dockerfile.alpine"),
            Some(Language::Dockerfile)
        );
        assert_eq!(
            Language::for_path("dev.Dockerfile"),
            Some(Language::Dockerfile)
        );
        assert_eq!(
            Language::for_path("a.containerfile"),
            Some(Language::Dockerfile)
        );
        assert_eq!(Language::for_path("Dockerfile.dockerignore"), None);
        assert_eq!(Language::for_path("dockerfile.rs"), Some(Language::Rust));
        assert_eq!(
            Language::for_path("rtl/a.sv"),
            Some(Language::SystemVerilog)
        );
        assert_eq!(Language::for_path("a.svh"), Some(Language::SystemVerilog));
        assert_eq!(Language::for_path("a.vh"), Some(Language::Verilog));
        assert_eq!(Language::for_path("a.v"), None);
        assert_eq!(Language::for_path("rtl/top.vhd"), Some(Language::Vhdl));
        assert_eq!(Language::for_path("a.vhdl"), Some(Language::Vhdl));
        assert_eq!(Language::for_path("a.vho"), Some(Language::Vhdl));
        assert_eq!(Language::for_path("tb.vht"), Some(Language::Vhdl));
        assert_eq!(Language::for_path("x/Makefile"), Some(Language::Makefile));
        assert_eq!(Language::for_path("makefile"), Some(Language::Makefile));
        assert_eq!(Language::for_path("GNUmakefile"), Some(Language::Makefile));
        assert_eq!(
            Language::for_path("fs/ext4/Kbuild"),
            Some(Language::Makefile)
        );
        assert_eq!(
            Language::for_path("scripts/Kbuild.include"),
            Some(Language::Makefile)
        );
        assert_eq!(Language::for_path("Makefile.am"), Some(Language::Makefile));
        assert_eq!(Language::for_path("Makefile.in"), Some(Language::Makefile));
        assert_eq!(
            Language::for_path("Makefile.common"),
            Some(Language::Makefile)
        );
        assert_eq!(Language::for_path("Makefile.toml"), Some(Language::Toml));
        assert_eq!(Language::for_path("rules.mk"), Some(Language::Makefile));
        assert_eq!(
            Language::for_path("NMakefile.mak"),
            Some(Language::Makefile)
        );
        assert_eq!(Language::for_path("a.make"), Some(Language::Makefile));
        assert_eq!(Language::for_path("makefile.rs"), Some(Language::Rust));
        assert_eq!(Language::for_path("pom.xml"), Some(Language::Xml));
        assert_eq!(Language::for_path("a/b.xsd"), Some(Language::Xml));
        assert_eq!(Language::for_path("a.xsl"), Some(Language::Xml));
        assert_eq!(Language::for_path("a.xslt"), Some(Language::Xml));
        assert_eq!(Language::for_path("icons/a.svg"), Some(Language::Xml));
        assert_eq!(Language::for_path("a.xhtml"), Some(Language::Xml));
        assert_eq!(Language::for_path("Info.plist"), Some(Language::Xml));
        assert_eq!(Language::for_path("feed.rss"), Some(Language::Xml));
        assert_eq!(Language::for_path("feed.atom"), Some(Language::Xml));
        assert_eq!(Language::for_path("a.wsdl"), Some(Language::Xml));
        assert_eq!(Language::for_path("App.xaml"), Some(Language::Xml));
        assert_eq!(Language::for_path("x/A.csproj"), Some(Language::Xml));
        assert_eq!(Language::for_path("A.vbproj"), Some(Language::Xml));
        assert_eq!(Language::for_path("A.fsproj"), Some(Language::Xml));
        assert_eq!(Language::for_path("A.vcxproj"), Some(Language::Xml));
        assert_eq!(Language::for_path("A.vcxproj.filters"), Some(Language::Xml));
        assert_eq!(
            Language::for_path("Directory.Build.props"),
            Some(Language::Xml)
        );
        assert_eq!(Language::for_path("a.targets"), Some(Language::Xml));
        assert_eq!(Language::for_path("a.nuspec"), Some(Language::Xml));
        assert_eq!(Language::for_path("Strings.resx"), Some(Language::Xml));
        assert_eq!(Language::for_path("x/Web.config"), Some(Language::Xml));
        assert_eq!(Language::for_path("a.kml"), Some(Language::Xml));
        assert_eq!(Language::for_path("a.gpx"), Some(Language::Xml));
        assert_eq!(Language::for_path("a.xul"), Some(Language::Xml));
        assert_eq!(Language::for_path("a.glade"), Some(Language::Xml));
        assert_eq!(Language::for_path("form.ui"), Some(Language::Xml));
        assert_eq!(Language::for_path("Main.storyboard"), Some(Language::Xml));
        assert_eq!(Language::for_path("View.xib"), Some(Language::Xml));
        assert_eq!(Language::for_path("a.iml"), Some(Language::Xml));
        assert_eq!(Language::for_path("a.xlf"), Some(Language::Xml));
        assert_eq!(Language::for_path("a.xliff"), Some(Language::Xml));
        assert_eq!(Language::for_path("phpunit.xml.dist"), Some(Language::Xml));
        assert_eq!(Language::for_path("a.dist"), None);
        assert_eq!(Language::for_path("x/docbookx.dtd"), Some(Language::Dtd));
        assert_eq!(Language::for_path("isolat1.ent"), Some(Language::Dtd));
        assert_eq!(Language::for_path("xml.rs"), Some(Language::Rust));
        assert_eq!(Language::for_path("a.lock"), None);
        assert_eq!(Language::for_path("a.b/c"), None);
        assert_eq!(Language::for_path("rs"), None);
    }

    #[test]
    fn finds_languages_by_shebang() {
        let cases = [
            ("#!/usr/bin/python", Some(Language::Python)),
            ("#!/usr/bin/python3", Some(Language::Python)),
            ("#!/usr/local/bin/python3.12", Some(Language::Python)),
            ("#! /usr/bin/env python", Some(Language::Python)),
            ("#!/usr/bin/env python3\r", Some(Language::Python)),
            ("#!/usr/bin/env -S python3 -u", Some(Language::Python)),
            (
                "#!/usr/bin/env -S PYTHONPATH=lib python3",
                Some(Language::Python),
            ),
            ("#!/usr/bin/env pypy3", Some(Language::Python)),
            ("#!/usr/bin/python3.13t", Some(Language::Python)),
            ("#!python", Some(Language::Python)),
            ("#!/usr/bin/env -S uv run --script", Some(Language::Python)),
            (
                "#!/usr/bin/env -S uv run --quiet --script",
                Some(Language::Python),
            ),
            ("#!/bin/sh", Some(Language::Shell)),
            ("#!/bin/sh -e", Some(Language::Shell)),
            ("#!/usr/bin/env bash", Some(Language::Shell)),
            ("#!/bin/bash\r", Some(Language::Shell)),
            (
                "#!/usr/bin/env -S bash -euo pipefail",
                Some(Language::Shell),
            ),
            ("#!/bin/dash", Some(Language::Shell)),
            ("#!/bin/ksh", Some(Language::Shell)),
            ("#!/usr/bin/env zsh", Some(Language::Shell)),
            ("#!/usr/bin/env fish", Some(Language::Fish)),
            ("#!/usr/bin/make -f", Some(Language::Makefile)),
            ("#!/usr/bin/env -S gmake -f", Some(Language::Makefile)),
            ("#!/usr/local/bin/fish -n", Some(Language::Fish)),
            ("#!/usr/bin/env node", Some(Language::JavaScript)),
            (
                "#!/usr/bin/env -S node --no-warnings",
                Some(Language::JavaScript),
            ),
            ("#!/usr/bin/nodejs", Some(Language::JavaScript)),
            ("#!/usr/bin/env groovy", Some(Language::Groovy)),
            ("#!/opt/groovy/bin/groovy -cp lib", Some(Language::Groovy)),
            ("#!/usr/bin/java --source 25", Some(Language::Java)),
            ("#!/usr/bin/env -S java --source 25", Some(Language::Java)),
            ("#!/usr/bin/env kotlin", Some(Language::Kotlin)),
            ("#!/usr/bin/env -S kotlinc -script", Some(Language::Kotlin)),
            ("#!/usr/bin/env kscript", Some(Language::Kotlin)),
            ("#!/usr/bin/env ts-node", Some(Language::TypeScript)),
            ("#!/usr/bin/env -S npx tsx", None),
            (
                "#!/usr/bin/env -S emacs --script",
                Some(Language::EmacsLisp),
            ),
            ("#!/usr/bin/emacs -x", Some(Language::EmacsLisp)),
            ("#!/usr/bin/env tsx", Some(Language::TypeScript)),
            (
                "#!/usr/bin/env -S deno run --allow-net",
                Some(Language::TypeScript),
            ),
            ("#!/usr/bin/env -S scala-cli shebang", Some(Language::Scala)),
            ("#!/usr/bin/env amm", Some(Language::Scala)),
            ("#!/usr/bin/env -S scala run", Some(Language::Scala)),
            ("#!/usr/bin/env swift", Some(Language::Swift)),
            ("#!/usr/bin/swift", Some(Language::Swift)),
            ("#!/usr/bin/env racket", Some(Language::Racket)),
            ("#! /usr/local/bin/racket -u", Some(Language::Racket)),
            ("#!/usr/bin/racketcs", Some(Language::Racket)),
            ("#!/usr/bin/env gracket", Some(Language::Racket)),
            ("#!/usr/bin/env lua", Some(Language::Lua)),
            ("#!/usr/bin/lua5.4", Some(Language::Lua)),
            ("#!/usr/local/bin/lua54", Some(Language::Lua)),
            ("#!/usr/bin/env luajit", Some(Language::Lua)),
            ("#!/usr/bin/luajit-2.1", Some(Language::Lua)),
            ("#!/usr/bin/luarocks", None),
            ("#!/usr/bin/python-config", None),
            ("#!/usr/bin/env -S uv run", None),
            ("#!/usr/bin/env perl", None),
            ("#!/bin/bash5", None),
            ("#!/usr/bin/env", None),
            ("#!", None),
            ("# /usr/bin/python", None),
            (" #!/bin/sh", None),
            ("python", None),
        ];
        for (line, lang) in cases {
            assert_eq!(Language::for_shebang(line), lang, "{line}");
        }
    }

    #[test]
    fn finds_scripts_by_first_line() {
        let script = "#!/usr/bin/env python3\nprint(1)\n";
        let edited = "#!/usr/bin/env python3\nprint(2)\n";
        let lang = |path, old: Option<&str>, new: Option<&str>| {
            let hunks = diff_texts(
                old.unwrap_or("").as_bytes(),
                new.unwrap_or("").as_bytes(),
                3,
            );
            language(&job(path, &hunks, old, new))
        };
        let python = Some(Language::Python);
        assert_eq!(lang("bin/x", Some(script), Some(edited)), python);
        // Only one side has to be a Python script.
        assert_eq!(lang("bin/x", Some(""), Some(script)), python);
        assert_eq!(lang("bin/x", Some(script), Some("")), python);
        assert_eq!(lang("bin/x", Some("x\n"), Some("y\n")), None);
        // The name comes first.
        assert_eq!(
            lang("x.sh", Some(script), Some(edited)),
            Some(Language::Shell)
        );
        // Only the texts we have count, even when a hunk shows the first
        // line of another.
        assert_eq!(lang("bin/x", None, Some(edited)), python);
        assert_eq!(lang("bin/x", Some("x\n"), None), None);
        assert_eq!(lang("bin/x", None, None), None);
        assert_eq!(lang("x.py", None, None), python);
    }

    #[test]
    fn finds_verilog_by_its_text() {
        let lang = |path, old: Option<&str>, new: Option<&str>| language(&job(path, &[], old, new));
        let verilog = Some(Language::Verilog);
        let module = "module top;\nendmodule\n";
        assert_eq!(lang("rtl/top.v", None, Some(module)), verilog);
        assert_eq!(lang("rtl/top.v", Some(module), Some("")), verilog);
        assert_eq!(lang("defs.v", None, Some("  `define W 8\r\n")), verilog);
        assert_eq!(lang("defs.v", None, Some("`timescale 1ns/1ps")), verilog);
        assert_eq!(lang("rtl/top.v", None, None), None);
        // Coq and Rocq files end in `.v` too.
        let coq = "Require Import List.\n(* A module\n   type. *)\nContext `{Monad M}.\n";
        assert_eq!(lang("theories/Basics.v", None, Some(coq)), None);
        assert_eq!(lang("x.sv", None, Some(coq)), Some(Language::SystemVerilog));
    }

    #[test]
    fn lines_take_colors_from_the_texts_by_number() {
        let old = "/* a\nb */\nc\n";
        let new = "/* a\nb */\nd\n";
        let hunks = diff_texts(old.as_bytes(), new.as_bytes(), 3);
        let comment = |n| vec![(0, n, Kind::Comment)];
        let plain = || vec![(0, 1, Kind::Identifier)];
        let colors = |old: Option<&str>, new: Option<&str>| {
            highlight_job(Language::C, &job("a.c", &hunks, old, new)).lines
        };
        // The lines are "/* a", "b */", "-c" and "+d".
        assert_eq!(
            colors(Some(old), Some(new)),
            [[comment(4), comment(4), plain(), plain()]]
        );
        // Context lines take the old side's colors without the new side.
        assert_eq!(
            colors(Some(old), None),
            [[comment(4), comment(4), plain(), vec![]]]
        );
        // Lines that the text doesn't have get no colors.
        assert_eq!(
            colors(None, Some("/* a\nb */\n")),
            [[comment(4), comment(4), vec![], vec![]]]
        );
    }

    #[test]
    fn splits_tokens_by_line() {
        let text = "let x = /* a\nb */ 1;\r\n\"s\nt\" y\n";
        let k = |s, e, k| (s, e, k);
        assert_eq!(
            highlight_text(Language::Rust, text),
            [
                vec![
                    k(0, 3, Kind::Keyword),
                    k(4, 5, Kind::Identifier),
                    k(6, 7, Kind::Operator),
                    k(8, 12, Kind::Comment)
                ],
                vec![
                    k(0, 4, Kind::Comment),
                    k(5, 6, Kind::Number),
                    k(6, 7, Kind::Punctuation)
                ],
                vec![k(0, 2, Kind::String)],
                vec![k(0, 2, Kind::String), k(3, 4, Kind::Identifier)],
            ]
        );
    }

    proptest! {
        /// Lexers must not panic on any text, and their tokens must be in
        /// order and fall on character boundaries.
        #[test]
        fn tokens_are_in_order(
            path in prop::sample::select(PATHS),
            text in prop_oneof![any::<String>(), texts().prop_map(|(t, _)| t)],
        ) {
            let lang = Language::for_path(path).expect("a language for each test path");
            let mut pos = 0;
            for (r, _) in lang.lex(&text).0 {
                prop_assert!(pos <= r.start && r.start < r.end && r.end <= text.len());
                prop_assert!(text.is_char_boundary(r.start) && text.is_char_boundary(r.end));
                pos = r.end;
            }
        }

        #[test]
        fn lines_are_covered(
            path in prop::sample::select(PATHS),
            (text, _) in texts(),
        ) {
            let lang = Language::for_path(path).expect("a language for each test path");
            let lines: Vec<&str> = text.split_inclusive('\n').collect();
            let out = highlight_text(lang, &text);
            prop_assert_eq!(out.len(), lines.len());
            for (l, spans) in lines.iter().zip(&out) {
                check_spans(l.strip_suffix('\n').unwrap_or(l), spans)?;
            }
        }

        #[test]
        fn every_hunk_line_is_covered(
            path in prop::sample::select(PATHS),
            (old, new) in texts(),
            context in 0u32..4,
        ) {
            let lang = Language::for_path(path).expect("a language for each test path");
            let hunks = diff_texts(old.as_bytes(), new.as_bytes(), context);
            let old_lines = highlight_text(lang, &old);
            let new_lines = highlight_text(lang, &new);
            for (has_old, has_new) in [(true, true), (true, false), (false, true), (false, false)] {
                let j = job(path, &hunks, has_old.then_some(&*old), has_new.then_some(&*new));
                let hl = highlight_job(lang, &j);
                prop_assert_eq!(hl.lines.len(), hunks.len());
                for (hunk, spans) in hunks.iter().zip(&hl.lines) {
                    prop_assert_eq!(spans.len(), hunk.lines.len());
                    for (line, spans) in hunk.lines.iter().zip(spans) {
                        check_spans(&line.text, spans)?;
                        // A line gets the colors of its line in its side's
                        // full text, and none without that text. Context
                        // lines use the new side when they can.
                        let from_old = || {
                            has_old.then_some(())?;
                            Some(&old_lines[line.old_no? as usize - 1])
                        };
                        let from_new = || {
                            has_new.then_some(())?;
                            Some(&new_lines[line.new_no? as usize - 1])
                        };
                        let want = match line.kind {
                            LineKind::Del => from_old(),
                            LineKind::Add => from_new(),
                            LineKind::Context => from_new().or_else(from_old),
                        };
                        prop_assert_eq!(spans, &want.cloned().unwrap_or_default());
                    }
                }
            }
        }
    }
}

/// Writes out the tokens of a list of files, for the scripts in
/// `dev/reference` that compare the lexers with the real ones. It is
/// ignored, so `cargo test` skips it.
///
/// `LEX_FILES` names a file with one path on each line. A line can start
/// with the name of a language and a tab, such as `Cpp\tfoo.h`, to lex
/// the file as that language. Otherwise the language comes from the
/// file's name. The tokens of the file on line `n`, counting from 0, go
/// to `n.tok` in the directory `LEX_OUT`, one token on each line as its
/// start, its end and its kind, such as `4 9 Keyword`. The offsets are in
/// bytes. A file that isn't UTF-8 gets no `.tok` file.
#[cfg(test)]
mod reference {
    use super::Language;

    const LANGUAGES: [Language; 37] = [
        Language::C,
        Language::Cmake,
        Language::Cpp,
        Language::Dockerfile,
        Language::Dtd,
        Language::EmacsLisp,
        Language::Fish,
        Language::Gitignore,
        Language::Groovy,
        Language::HipHop,
        Language::Html,
        Language::Java,
        Language::JavaScript,
        Language::Json,
        Language::Kotlin,
        Language::Latex,
        Language::LatexPackage,
        Language::LlvmIr,
        Language::Lua,
        Language::Makefile,
        Language::Markdown,
        Language::Python,
        Language::Racket,
        Language::Rhombus,
        Language::Rust,
        Language::Scala,
        Language::Scribble,
        Language::Shell,
        Language::Swift,
        Language::SystemVerilog,
        Language::Toml,
        Language::TypeScript,
        Language::Verilog,
        Language::Vhdl,
        Language::Xml,
        Language::Yaml,
        Language::Zig,
    ];

    #[test]
    #[ignore]
    fn dump_tokens() {
        use std::fmt::Write;
        let var = |name| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
        let list = std::fs::read_to_string(var("LEX_FILES")).expect("reading LEX_FILES");
        let out = std::path::PathBuf::from(var("LEX_OUT"));
        std::fs::create_dir_all(&out).expect("creating LEX_OUT");
        for (n, line) in list.lines().enumerate() {
            let (lang, path) = match line.split_once('\t') {
                Some((name, path)) => {
                    let lang = LANGUAGES
                        .into_iter()
                        .find(|l| format!("{l:?}") == name)
                        .unwrap_or_else(|| panic!("no language named {name}"));
                    (lang, path)
                }
                None => {
                    let lang = Language::for_path(line)
                        .unwrap_or_else(|| panic!("no language for {line}"));
                    (lang, line)
                }
            };
            let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("reading {path}: {e}"));
            let Ok(text) = String::from_utf8(bytes) else {
                continue;
            };
            let mut s = String::new();
            for (r, k) in &lang.lex(&text).0 {
                writeln!(s, "{} {} {k:?}", r.start, r.end).expect("writing to a string");
            }
            std::fs::write(out.join(format!("{n}.tok")), s).expect("writing a .tok file");
        }
    }
}
