#!/usr/bin/env python3
"""Patches LuaTeX so that it reports where the tokens it reads are.

When TERGI_TOKENS names a file, LuaTeX writes a line to it for each
thing that its tokenizer, `get_next`, does with the text of a file it
reads with `\\input` or as the main document. Nothing else changes, but
that TeX no longer stops after 100 errors. The lines are:

- `F <depth> <path>`: TeX starts reading the file at that depth in its
  stack of open files. The path is absolute.
- `T <depth> <line> <start> <end> <kind> <cat> <char> <cat \\> <cat %>
  <cat a> <skipping>`: a token. The kind is `w` for a control word, `s`
  for a control symbol, `a` for an active character, `p` for the `\\par`
  of an empty line, and `c` for a character, whose category and code
  come next (-1 for the others). The next three are the categories of
  `\\`, `%` and `a` when TeX read it, which tell whether it read the
  text verbatim. The last is 1 if TeX read it while skipping the text
  of a false conditional, and 0 if not.
- `C <depth> <line> <start> <end> <char> <cat \\> <cat %> <cat a>
  <skipping>`: a comment, to the end of the line.
- `D ...`, the same: a character that TeX ignores, such as a space at
  the start of a line, or rejects as invalid.
- `S ...`, the same: the rest of a line that an end-of-line character in
  its middle skips.
- `R <depth> <line> <start> <units> <length>`: TeX replaced the `^^`
  sequence of `length` bytes at `start` in a control sequence's name
  with the character it stands for, in `units` bytes, and moved the
  rest of the line back.

Positions are offsets in bytes from the start of the line, as TeX holds
it in its buffer, after the replacements that the `R` lines before
them report. The end of a token that is the end-of-line character
itself is one past the line's text.

Usage: instrument.py <texlive source tree>
"""

import pathlib
import re
import sys

root = pathlib.Path(sys.argv[1]) / "texk/web2c/luatexdir/tex"


def patch(name, edit):
    path = root / name
    text = path.read_text()
    path.write_text(edit(text))


def sub(pattern, replacement, text, count):
    """Replace exactly `count` matches of a regular expression."""
    new, n = re.subn(pattern, replacement, text)
    if n != count:
        sys.exit(f"{pattern!r} matched {n} times, not {count}")
    return new


HEADER = r'''
/* tergi: report where the tokens that TeX reads from files are. */
#include <stdio.h>
#include <stdlib.h>

static FILE *tergi_out;
static int tergi_ready;
static int tergi_start;
static int tergi_end;
static int tergi_kind;

static FILE *tergi_file(void)
{
    if (!tergi_ready) {
        const char *path = getenv("TERGI_TOKENS");
        tergi_ready = 1;
        if (path != NULL && *path != 0)
            tergi_out = fopen(path, "w");
    }
    return tergi_out;
}

void tergi_open(int depth, const char *name)
{
    FILE *f = tergi_file();
    char *path;
    if (f == NULL)
        return;
    path = realpath(name, NULL);
    fprintf(f, "F %d %s\n", depth, path != NULL ? path : name);
    free(path);
}

static void tergi_log(int what, int start, int end)
{
    FILE *f;
    if (iname <= 21 || (f = tergi_file()) == NULL)
        return;
    fprintf(f, "%c %d %d %d %d %d %d %d %d %d\n", what, (int) iindex, line,
            start - istart, end - istart, (int) cur_chr,
            (int) get_cat_code(cat_code_table_par, '\\'),
            (int) get_cat_code(cat_code_table_par, '%'),
            (int) get_cat_code(cat_code_table_par, 'a'),
            scanner_status == skipping);
}

static void tergi_reduced(int start, int units, int length)
{
    FILE *f;
    if (iname <= 21 || (f = tergi_file()) == NULL)
        return;
    fprintf(f, "R %d %d %d %d %d\n", (int) iindex, line, start - istart,
            units, length);
}

static void tergi_token(void)
{
    FILE *f;
    int kind = tergi_kind == 0 ? 'c' : tergi_kind;
    if (iname <= 21 || (f = tergi_file()) == NULL)
        return;
    fprintf(f, "T %d %d %d %d %c %d %d %d %d %d %d\n", (int) iindex, line,
            tergi_start - istart, (tergi_end >= 0 ? tergi_end : iloc) - istart, kind,
            kind == 'c' ? (int) cur_cmd : -1, kind == 'c' ? (int) cur_chr : -1,
            (int) get_cat_code(cat_code_table_par, '\\'),
            (int) get_cat_code(cat_code_table_par, '%'),
            (int) get_cat_code(cat_code_table_par, 'a'),
            scanner_status == skipping);
}
'''


def textoken(text):
    text = text.replace('#include "ptexlib.h"\n', '#include "ptexlib.h"\n' + HEADER, 1)
    # Only the version of get_next_file that's compiled; another one is
    # under #if 0.
    head = "static boolean get_next_file(void)\n{\n    int c = 0;\n"
    start = text.index(head)
    end = text.index("    Notice that a code like", start)
    f = text[start:end]
    f = sub(r"(  SWITCH:\n    if \(iloc <= ilimit\) \{\n)",
            r"\1        tergi_start = iloc;\n        tergi_end = -1;\n        tergi_kind = 0;\n", f, 1)
    f = sub(r"cur_cs = active_to_cs\(", "tergi_kind = 'a';\n                    cur_cs = active_to_cs(", f, 3)
    f = sub(r"(\n *)(iloc = ilimit \+ 1;\n *cur_cs = par_loc;)",
            r"\1if (iloc < ilimit) tergi_log('S', iloc, ilimit);\1tergi_kind = 'p';\1tergi_end = iloc;\1\2", f, 1)
    f = sub(r"(\n *)(iloc = ilimit \+ 1;\n *cur_cmd = spacer_cmd;)",
            r"\1if (iloc < ilimit) tergi_log('S', iloc, ilimit);\1tergi_end = iloc;\1\2", f, 1)
    # The end of a line in skip_blanks state is ignored.
    f = sub(r"(case car_ret_cmd:\n *)(iloc = ilimit \+ 1;\n *goto SWITCH;)",
            r"\1tergi_log('D', tergi_start, iloc);\n"
            r"                    if (iloc < ilimit) tergi_log('S', iloc, ilimit);\n"
            r"                    \2", f, 1)
    f = sub(r"(case comment_cmd:\n *(?:/\*tex[^*]*\*/\n *)?)(iloc = ilimit \+ 1;)",
            r"\1tergi_log('C', tergi_start, ilimit + 1);\n                    \2", f, 3)
    f = sub(r"(case ignore_cmd:\n *)(goto SWITCH;)",
            r"\1tergi_log('D', tergi_start, iloc);\n                    \2", f, 3)
    f = sub(r"(case spacer_cmd:\n *(?:/\*tex[^*]*\*/\n *)?)(goto SWITCH;)",
            r"\1tergi_log('D', tergi_start, iloc);\n                    \2", f, 2)
    f = sub(r"(\n *)(invalid_character_error\(\);)",
            r"\1tergi_log('D', tergi_start, iloc);\1\2", f, 3)
    text = text[:start] + f + text[end:]
    text = sub(r"(\n *)(cur_cs = null_cs;)", r"\1tergi_kind = 's';\1\2", text, 1)
    text = sub(r"(\n *)(cur_cs = id_lookup\(iloc, k - iloc\);)",
               r"""\1{
                int tergi_k = iloc;
                int tergi_c;
                int tergi_cat;
                do_buffer_to_unichar(tergi_c, tergi_k);
                do_get_cat_code(tergi_cat, tergi_c);
                tergi_kind = tergi_cat == letter_cmd ? 'w' : 's';
            }\1\2""", text, 1)
    text = sub(r"(\n *)(\*kk = k;)",
               r"\1tergi_reduced(*kk - 1, k - *kk + 1, d + k - *kk + 1);\1\2", text, 1)
    text = sub(r"(        if \(!get_next_file\(\)\)\n            goto RESTART;\n)",
               r"\1        tergi_token();\n", text, 1)
    return text


def texfileio(text):
    text = text.replace('#include "ptexlib.h"\n',
                        '#include "ptexlib.h"\nvoid tergi_open(int depth, const char *name);\n', 1)
    return sub(r"(\n *)(full_source_filename_stack\[in_open\] = xstrdup\(fullnameoffile\);)",
               r"\1\2\1tergi_open(in_open, fullnameoffile);", text, 1)


def errors(text):
    return sub(r"if \(error_count == 100\)", "if (0)", text, 1)


patch("textoken.c", textoken)
patch("texfileio.c", texfileio)
patch("errors.c", errors)
