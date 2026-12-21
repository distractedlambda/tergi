# Comparing the lexers with the real ones

The lexers in `src/highlight` follow the lexers and readers of their
languages. The scripts here check that they agree. Each one runs the
real lexer over a corpus of real files or random texts, and compares
its tokens with tergi's. They need software that the dev image doesn't
have, such as LLVM or Racket, so they run in containers of their own
and aren't part of `cargo test`. The `Reference lexers` workflow in
`.github/workflows/reference.yml` runs them in CI when the lexers
change. It runs them with docker rather than podman, and keeps the
layers of the images in the Actions cache.

To run one, give its name to `run.sh`. You need podman, or docker
with `PODMAN=docker`.

```sh
dev/reference/run.sh python
```

The first run builds the images, which can take a few minutes. Each
image holds the real lexer and the files it's checked on, so later
runs reuse them and need no network. Each run copies those files and
writes tergi's tokens to `/tmp/tergi-reference/<name>`, or to
`$TERGI_REFERENCE_DIR/<name>`.
Checks that generate random texts read `CASES` for how many to make
and `SEED` to choose them, so `CASES=100000 dev/reference/run.sh c`
searches harder.

A check prints up to a few disagreements, with the file and line of
each, and a summary. It fails if there's any disagreement that it
doesn't list as known.

## The checks

Each name is a directory here. The defaults for `CASES` are small, so
that each check runs in a minute or two once its image is built.

- `c`: clang 19's raw lexer on random texts, each read as C23 and as
  C++23.
- `cmake`: CMake's own lexer, with its parser's steps, on random texts
  and the CMake files in CMake's source. Random `message()` calls run
  with `cmake -P` check escapes and variable references.
- `dockerfile`: the Dockerfile parser of BuildKit 0.35.1, and its
  `shell` package, on random texts and the Dockerfiles in BuildKit's
  source and in a few projects, such as the official Python, PHP and
  Node.js images.
- `elisp`: the reader of Emacs 31.1 on random texts, random atoms, and
  the Lisp files in Emacs's source and tests.
- `fish`: the parser and highlighter of fish 4.9.3 on random texts and
  the `.fish` files in fish's source.
- `groovy`: the lexer and parser of Groovy 6.0.0 on the Groovy files
  of Groovy, Gradle and Spock, which hold their sources, tests, build
  scripts and samples, and the pipelines of Jenkins's infrastructure,
  and its lexer on random texts. It also checks where keywords are
  names, as in `a.class` and `[in: 1]`.
- `html`: the tokenizer and tree builder of parse5 8.1.1 on random
  texts, the inputs of html5lib's tokenizer and tree construction
  tests, WPT's tests of HTML's syntax, the source of the HTML
  standard, and the HTML documentation of Python 3.14.0 and Bootstrap
  3.4.1. It also checks scripts and event handlers against tergi's
  JavaScript and JSON lexers, on their text alone.
- `java`: javac's tokenizer and parser from JDK 27.0.1 on the source
  of JDK 27 and its tests of the compiler. It also checks where
  contextual keywords, such as `var`, `record` and `yield`, are
  keywords.
- `javascript`: acorn on the files of a few popular npm packages.
- `kotlin`: the lexer and parser of the Kotlin 2.4.21 compiler on
  random texts and the Kotlin files of the compiler's repository and
  of a few libraries, such as kotlinx.coroutines, Ktor and OkHttp. It
  also checks where soft keywords, such as `data`, `get` and `by`, are
  keywords.
- `llvm`: LLLexer from LLVM 23.1.6 on the `.ll` files in LLVM's
  tests.
- `lua`: the lexer and parser of Lua 5.5.1, built with hooks that
  report where its tokens are, on random texts, random programs,
  Lua's tests and the Lua files of Neovim, LuaRocks, Penlight, Kong
  and KOReader.
- `make`: GNU make 4.4.1, patched to report how it reads each line
  and where its references are, on random texts and the makefiles of
  Linux 6.12, Buildroot 2024.11, git 2.47.1 and make itself. It also
  checks the shell commands in recipes, `!=` values and calls of
  `shell` against tergi's shell lexer, on the commands that make would
  run.
- `python`: the tokenizer and parser of Python 3.15.2 on CPython's
  source and a few large packages.
- `racket`: Racket 9.3's reader and @-reader on random atoms, random
  texts, and the Racket, Scribble and at-exp files in Racket's source.
- `rust`: rustc's lexer, from the crate `ra-ap-rustc_lexer` 0.183.0,
  and its escapes, from `rustc-literal-escaper` 0.0.8, on random texts
  and the `.rs` files in Rust 1.100.0's source.
- `scala`: the scanner and parser of Scala 3.10.1 on the sources and
  tests of Scala 3 and Scala 2.13, cats, ZIO and scala-xml, and the
  scanner on random texts. It also checks where soft keywords, such as
  `using` and `inline`, are keywords.
- `sh`: bash 5.3, patched to report where its tokens are, on random
  texts, bash's own tests and examples, and the shell scripts in git's
  source and bash-completion.
- `shrubbery`: the shrubbery lexer that DrRacket uses, on random texts
  and the Rhombus files in the Rhombus repository.
- `swift`: the parser of swift-syntax 604.0.0, from Swift 6.4.3, on
  the Swift files of a few packages, such as swift-syntax, swift-nio,
  Alamofire and SwiftLint, and its lexer on random texts. It also
  checks where Swift's contextual words, such as `get` and `some`, are
  keywords.
- `tex`: LuaTeX 1.18, patched to report where the tokens it reads from
  files are, on random texts that a Lua loop reads without running
  them, on random LaTeX documents that use LaTeX's, listings',
  fancyvrb's, hyperref's and comment's verbatim text, and on the
  manuals of LaTeX, amsmath, beamer and hyperref, `lshort` and
  `l2tabu`, all run with LuaLaTeX from TeX Live 2024.
- `typescript`: the parser of the TypeScript compiler 6.0.3 on the
  TypeScript files of a few npm packages, such as effect, rxjs, zod
  and type-fest. It also checks where TypeScript's own words, such as
  `type` and `readonly`, are keywords.
- `verilog`: the lexer of slang 12.2, through its Python bindings, on
  random texts and the Verilog and SystemVerilog files of sv-tests,
  Ibex, the UVM library, Icarus Verilog's tests and PicoRV32. It
  follows slang's preprocessor and parser where they read tokens
  differently, such as the digits after `'h`.
- `vhdl`: the scanner of GHDL 5.0.1, from libghdl through ctypes, on
  random texts and the VHDL files of GHDL's tests and libraries,
  OSVVM, UVVM, VUnit, NEORV32 and Open Logic.
- `xml`: expat 2.10.0, patched to report where its tokens are and to
  take the names of the fifth edition of XML 1.0, on random texts,
  documents and DTDs, the W3C's XML conformance tests, and the XML of
  a few projects, such as DocBook's DTD and stylesheets, XHTML's DTDs,
  SVG icons, Maven, Ant, MSBuild, Tomcat, Android resources, feeds and
  libxml2's tests.
- `yaml`: saphyr-parser on the YAML test suite and the YAML files of a
  few large projects. Its property test in `src/highlight/yaml.rs`
  covers random documents.
- `zig`: the tokenizer from Zig 0.17.1 on Zig's own `lib` directory.

The JSON, Markdown, TOML and `.gitignore` lexers have property tests
in `cargo test` that check them against a model, a library or git, so
they don't need a check here.
`design/diffs.md` says what each check found when we wrote the
lexers, and which differences are known.

## How a check works

Each directory here is one check. It has a `Containerfile` for the
image with the real lexer, and two scripts that run in that image.
`run.sh` does four things:

1. It builds the dev image from `dev/Containerfile` and the check's
   image from its `Containerfile`.
2. It runs `prepare <work>`, which copies the corpus from the image
   into the work directory, or generates the random texts there. The
   dev image can't see inside the check's image, so the files have to
   be in the work directory. It writes their paths to
   `<work>/files.txt`, one on each line.
3. It runs the ignored test `highlight::reference::dump_tokens` in the
   dev image. That lexes each file in `files.txt` and writes its
   tokens to `<work>/tokens/<n>.tok`, where `n` is the line of the file
   in `files.txt`, counting from 0. Each line of a `.tok` file is one
   token, as its start, its end and its kind, such as `4 9 Keyword`.
   The offsets are in bytes. tergi joins tokens of the same kind that
   touch, except identifiers.
4. It runs `compare <work>`, which runs the real lexer over the same
   files and checks tergi's tokens against it.

The project and the work directory are mounted at the same paths in
both images, so the paths in `files.txt` work in each. A line of
`files.txt` can start with the name of a language and a tab, such as
`Cpp\tfoo.h`. tergi then lexes the file as that language rather than
guessing from its name. The names are those of `Language` in
`src/highlight/mod.rs`.

To add a check, make a directory with those three files and add its
name to the list in the workflow. Download everything in the
`Containerfile` rather than in `prepare`, so that podman caches it with
the image. Pin the version of everything it downloads, so that a check
only starts failing when tergi changes. Download with `curl --retry 5`.
When a base image such as `debian:trixie-slim` changes, CI builds all
the images again at once, and GitHub answers some of their downloads
with error 429 (too many requests). curl only tries again when it's
told to. Download GNU's releases from `ftp.gnu.org`, not
`ftpmirror.gnu.org`, which sends each request to a mirror near it. In
CI, one of those mirrors failed curl's certificate check, which trying
again doesn't help with.
