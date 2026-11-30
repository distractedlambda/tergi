#!/usr/bin/env python3
"""Checks tergi's colors for Makefiles against GNU make.

Usage:

    check.py prepare <work>
    check.py compare <work>

prepare copies the makefiles of the corpus to the work directory, makes
random ones, and runs make-tokens, the make that instrument.py patches,
on each. It keeps the ones that make reads without an error, along with
the log that make writes about each. From the logs it works out what
tergi should color, and writes the shell commands in each makefile to
files of their own, as make would run them, so that tergi lexes them
with its shell lexer. It lists all of those files in files.txt.

compare checks tergi's tokens for each makefile against what make read.
The log names the buffers that make reads and the places in them, and
this script finds where each byte of a buffer came from by doing to the
lines what make does: joining them as readline does, then
collapse_continuations, find_map_unquote and so on. It checks each
buffer it makes against the one in the log, so that it can say which
bytes make read as what. It checks that:

  - Comments get the comment color, from the `#` that make cuts the
    line at to the end of the line.
  - Directives, modifiers such as `export`, conditionals, `define`,
    `endef`, the names of functions in calls, and special targets such
    as `.PHONY` get the keyword color.
  - The operators of assignments, the colons of rules, the `|` before
    order-only prerequisites and the `:` and `=` of substitution
    references get the operator color.
  - The `$(`, `${` and `)` of each reference and call, and the commas
    that split the arguments of a call, get the punctuation color, and
    so do the parentheses and comma of `ifeq (a,b)`, and the `;` that
    starts a rule's recipe.
  - The names of variables, in assignments and references, and targets
    and prerequisites without references are identifiers, and they
    start and end where they do for make.
  - `$$` and the backslashes that make takes out get the escape color.
  - Each line of a recipe, each `!=` value and the argument of each
    call of `shell` has the colors that tergi's shell lexer gives the
    command that make would run, with each reference as a word, and the
    references keep their own colors. The flags `@`, `-` and `+` get
    the operator color.

Some text make doesn't read, such as the rest of a line after
`endif`, which is an error, and the lines of a rule without targets. The
checks skip those, and files that set SHELL skip the shell commands.
"""

import concurrent.futures
import json
import os
import pathlib
import random
import shutil
import subprocess
import sys

NOWHERE = -1
KINDS = {
    "Comment", "String", "Escape", "Number", "Constant", "Keyword", "Type",
    "Attribute", "Lifetime", "Operator", "Punctuation", "Identifier",
}
SPECIAL_TARGETS = {
    b".DEFAULT", b".DELETE_ON_ERROR", b".EXPORT_ALL_VARIABLES", b".IGNORE",
    b".INTERMEDIATE", b".LOW_RESOLUTION_TIME", b".NOTINTERMEDIATE",
    b".NOTPARALLEL", b".ONESHELL", b".PHONY", b".POSIX", b".PRECIOUS",
    b".SECONDARY", b".SECONDEXPANSION", b".SILENT", b".SUFFIXES", b".WAIT",
}
SPACE = b" \t\n\r\x0b\x0c"
BLANK = b" \t"


class Mismatch(Exception):
    """The script's idea of a buffer isn't make's, so it can't check the
    file."""


class Buf:
    """Bytes that make reads, with the place in the source of each."""

    def __init__(self, b=b"", src=()):
        self.b = bytearray(b)
        self.src = list(src)

    def push(self, c, s):
        self.b.append(c)
        self.src.append(s)

    def extend(self, other, a=0, e=None):
        e = len(other.b) if e is None else e
        self.b += other.b[a:e]
        self.src += other.src[a:e]

    def slice(self, a, e=None):
        e = len(self.b) if e is None else e
        return Buf(self.b[a:e], self.src[a:e])

    def at(self, i):
        return self.b[i] if 0 <= i < len(self.b) else 0

    def __len__(self):
        return len(self.b)


def readline(text, i):
    """The logical line at `i`, as readline reads it, where it ends in
    the source, and where the next one starts."""
    buf = Buf()
    while True:
        nl = text.find(b"\n", i)
        end = len(text) if nl < 0 else nl
        for k in range(i, end):
            buf.push(text[k], k)
        if nl < 0:
            if buf.b and buf.b[-1] == ord("\n"):
                end = buf.src[-1]
            return buf, end, end if nl < 0 else nl + 1
        i = nl + 1
        end = nl
        if buf.b and buf.b[-1] == ord("\r"):
            buf.b.pop()
            buf.src.pop()
            end -= 1
        n = len(buf.b) - len(buf.b.rstrip(b"\\"))
        if n % 2 == 0:
            return buf, end, i
        buf.push(ord("\n"), nl)


def backslashes(b, frm, i):
    n = 0
    while i - n - 1 >= frm and b[i - n - 1] == ord("\\"):
        n += 1
    return n


def collapse(buf):
    """collapse_continuations, and the backslashes it takes out."""
    out = Buf()
    dropped = []
    i = 0
    b = buf.b
    while True:
        q = b.find(b"\n", i)
        if q < 0:
            break
        n = backslashes(b, 0, q)
        drop = n - n // 2
        out.extend(buf, i, q - drop)
        dropped += buf.src[q - drop:q]
        i = q + 1
        if n % 2 == 1:
            while i < len(b) and b[i] in BLANK:
                i += 1
            while out.b and out.b[-1] in BLANK:
                out.b.pop()
                out.src.pop()
            out.push(ord(" "), NOWHERE)
        else:
            out.push(ord("\n"), buf.src[q])
    out.extend(buf, i)
    return out, dropped


def find_map_unquote(buf, frm, stops, variables):
    """find_map_unquote, which takes backslashes out of `buf`, and the
    backslashes and quoted stops it finds."""
    escapes = []
    b = buf.b
    p = frm
    while True:
        while p < len(b) and b[p] not in stops and not (variables and b[p] == ord("$")):
            p += 1
        if p >= len(b):
            return None, escapes
        if b[p] == ord("$"):
            if p + 1 >= len(b):
                return None, escapes
            op = b[p + 1]
            p += 2
            if op in b"({":
                cl = ord(")") if op == ord("(") else ord("}")
                count = 1
                while p < len(b):
                    if b[p] == op:
                        count += 1
                    elif b[p] == cl:
                        count -= 1
                        if count == 0:
                            p += 1
                            break
                    p += 1
            continue
        n = backslashes(b, frm, p)
        if n == 0:
            return p, escapes
        escapes += buf.src[p - n:p]
        drop = n - n // 2
        del b[p - n:p - n + drop]
        del buf.src[p - n:p - n + drop]
        p -= drop
        if n % 2 == 0:
            return p, escapes
        escapes.append(buf.src[p])
        p += 1


def collapse_in_refs(buf):
    """What new_job does to a line of a recipe."""
    out = Buf()
    escapes = []
    b = buf.b
    i = 0
    while True:
        r = b.find(b"$", i)
        if r < 0:
            break
        r += 1
        out.extend(buf, i, r)
        i = r
        if buf.at(r) not in b"({" or r >= len(b):
            continue
        op = b[r]
        cl = ord(")") if op == ord("(") else ord("}")
        out.push(op, buf.src[i])
        i += 1
        outref = len(out)
        count = 0
        while i < len(b):
            c = b[i]
            if c == cl:
                count -= 1
                if count < 0:
                    break
                out.push(c, buf.src[i])
                i += 1
            elif c == ord("\\") and buf.at(i + 1) == ord("\n"):
                if backslashes(b, r + 1, i) % 2 == 1:
                    out.push(c, buf.src[i])
                    i += 1
                else:
                    escapes.append(buf.src[i])
                    i += 2
                    while i < len(b) and b[i] in SPACE:
                        i += 1
                    while len(out) > outref and out.b[-1] in BLANK:
                        out.b.pop()
                        out.src.pop()
                    out.push(ord(" "), NOWHERE)
            else:
                if c == op:
                    count += 1
                out.push(c, buf.src[i])
                i += 1
    out.extend(buf, i)
    return out, escapes


def chop(buf):
    """The lines of a recipe, as chop_commands splits them."""
    lines = []
    b = buf.b
    p = 0
    while p < len(b):
        end = p
        while True:
            end = b.find(b"\n", end)
            if end < 0:
                end = len(b)
                break
            if end > p and b[end - 1] == ord("\\") and backslashes(b, p, end) % 2 == 1:
                end += 1
                continue
            break
        lines.append(buf.slice(p, end))
        p = end
        if p < len(b):
            p += 1
    return lines


def next_token(b, i):
    while i < len(b) and b[i] in SPACE:
        i += 1
    return i


def end_of_token(b, i):
    while i < len(b) and b[i] not in SPACE:
        i += 1
    return i


class Events:
    def __init__(self, lines):
        self.lines = lines
        self.i = 0

    def peek(self):
        return self.lines[self.i] if self.i < len(self.lines) else None

    def next(self):
        e = self.peek()
        self.i += 1
        return e

    def take(self, tag):
        e = self.next()
        if e is None or e[0] != tag:
            raise Mismatch(f"expected {tag} in the log, found {e}")
        return e

    def hex(self, tag):
        e = self.take(tag)
        return bytes.fromhex(e[1]) if len(e) > 1 else b""


class Expansion:
    """The references that make found when it expanded part of a buffer."""

    def __init__(self, start, length):
        self.start = start
        self.length = length
        self.events = []


class Expect:
    """What tergi should color in one makefile."""

    def __init__(self, text):
        self.text = text
        self.tokens = []
        self.skips = []
        self.scripts = []
        self.shell_set = False

    def emit(self, buf, a, e, kind):
        k = a
        while k < e:
            if buf.src[k] == NOWHERE:
                k += 1
                continue
            s = buf.src[k]
            j = k + 1
            while j < e and buf.src[j] == buf.src[j - 1] + 1:
                j += 1
            self.tokens.append((s, buf.src[j - 1] + 1, kind))
            k = j

    def emit_src(self, srcs, kind):
        for s in srcs:
            if s != NOWHERE:
                self.tokens.append((s, s + 1, kind))

    def skip_src(self, a, e):
        if a < e:
            self.skips.append((a, e))

    def skip(self, buf, a, e, line_end=None):
        """Skip bytes `a` to `e` of `buf`, or to the end of the line."""
        srcs = [s for s in buf.src[a:e] if s != NOWHERE]
        if line_end is not None and srcs:
            # A file that ends right after a line continuation leaves its
            # line feed in the line, which the shell's colors can cover.
            line_end = max(line_end, max(srcs) + 1)
        if line_end is not None and a < len(buf.src):
            start = next((s for s in buf.src[a:] if s != NOWHERE), line_end)
            self.skip_src(start, line_end)
        elif srcs:
            self.skip_src(min(srcs), max(srcs) + 1)


def read_expansion(ev, name, buf):
    """Read an EXP event and what follows it up to END, with the events in
    the coordinates of `buf`."""
    e = ev.take("EXP")
    if e[1] != name:
        raise Mismatch(f"expected an expansion of {name}, found {e}")
    x = Expansion(int(e[2]), int(e[3]))
    while True:
        e = ev.next()
        if e is None:
            raise Mismatch("the log ends in an expansion")
        if e[0] == "END":
            return x
        x.events.append((e[0], *map(int, e[1:])))


def spans(x):
    """The places of the references, calls and `$$` in an expansion."""
    out = []
    for e in x.events:
        if e[0] in ("R", "F"):
            out.append((e[1], e[2] if e[0] == "R" else e[4]))
        elif e[0] == "D":
            out.append((e[1], e[1] + 2))
    return out


def top_level(sp, a, e):
    """The spans in `a` to `e` that no other span there holds."""
    inside = sorted(s for s in sp if a <= s[0] and s[1] <= e)
    out = []
    for s in inside:
        if out and s[0] < out[-1][1]:
            continue
        out.append(s)
    return out


def name_runs(buf, a, e, sp, end):
    """The literal runs of a name, without a `$` at `end`, the end of the
    text that make expands, which is only a `$`."""
    runs = []
    for s, t in literal_runs(a, e, sp):
        if t == end and buf.b[t - 1] == ord("$"):
            t -= 1
        if s < t:
            runs.append((s, t))
    return runs


def literal_runs(a, e, sp):
    """The runs of bytes in `a` to `e` outside of the spans."""
    runs = []
    k = a
    for s, t in top_level(sp, a, e):
        if k < s:
            runs.append((k, s))
        k = max(k, t)
    if k < e:
        runs.append((k, e))
    return runs


class Lexer:
    """Works out what tergi should color, from make's log."""

    def __init__(self, text, events):
        self.text = text
        self.ev = Events(events)
        self.x = Expect(text)
        self.pos = 0
        self.first = True
        self.prefix = ord("\t")
        # The rule whose recipe lines are coming: its prefix and its lines.
        self.rule = None
        self.ignored = False
        self.recorded = []

    # Lines -----------------------------------------------------------

    def line(self):
        buf, end, self.pos = readline(self.text, self.pos)
        if self.first and buf.b.startswith(b"\xef\xbb\xbf"):
            buf = buf.slice(3)
        self.first = False
        if bytes(buf.b) != self.ev.hex("RAW"):
            raise Mismatch(f"line at {buf.src[:1]} reads differently")
        return buf, end

    def record(self):
        if self.rule is not None and (self.rule[1] or not self.rule[2]):
            self.recorded.append(self.rule)
        self.rule = None
        self.ignored = False

    def run(self):
        while self.ev.peek() is not None and self.ev.peek()[0] == "RAW":
            buf, end = self.line()
            nxt = self.ev.peek()
            if not buf.b:
                continue
            if nxt is not None and nxt[0] == "RECIPE":
                self.ev.next()
                if self.rule is None:
                    raise Mismatch("a recipe line without a rule")
                self.rule[1].append(buf.slice(1))
                if not self.rule[2]:
                    self.x.skip(buf, 0, len(buf), end)
                continue
            if nxt is not None and nxt[0] == "RECIPE_IGN":
                self.ev.next()
                self.x.skip(buf, 0, len(buf), end)
                continue
            self.logical(buf, end)
        self.record()
        self.recipes()
        if self.ev.peek() is not None:
            raise Mismatch(f"unexpected event {self.ev.peek()}")

    def logical(self, raw, end):
        col, dropped = collapse(raw)
        c, escapes = find_map_unquote(col, 0, b"#", True)
        comment = None
        if c is not None:
            comment = col.src[c]
            del col.b[c:]
            del col.src[c:]
        if bytes(col.b) != self.ev.hex("COL"):
            raise Mismatch(f"COL differs at {raw.src[:1]}")
        escapes = dropped + escapes
        e = self.ev.peek()
        tag = e[0]
        if tag in ("ASSIGN", "DEFINE", "UNDEFINE"):
            self.finish_line(comment, end, escapes)
            self.record()
            self.assignment(col)
        elif tag == "BLANK":
            self.ev.next()
            self.finish_line(comment, end, escapes)
        elif tag == "COND":
            self.finish_line(comment, end, escapes)
            self.conditional(col)
        elif tag == "DIRECTIVE":
            self.finish_line(comment, end, escapes)
            self.record()
            self.ev.next()
            s, t = int(e[1]), int(e[2])
            self.x.emit(col, s, t, "Keyword")
            x = read_expansion(self.ev, "col", col)
            if bytes(col.b[s:t]) in (b"export", b"unexport"):
                self.names(col, x.start, x.start + x.length, x)
            else:
                self.refs(col, x)
        elif tag == "RULE":
            self.record()
            self.rule_line(raw, end)
        else:
            raise Mismatch(f"unexpected event {e}")

    def finish_line(self, comment, end, escapes):
        limit = end if comment is None else comment
        if limit < end:
            self.x.tokens.append((limit, end, "Comment"))
        self.x.emit_src([s for s in escapes if s < limit], "Escape")

    # References ------------------------------------------------------

    def refs(self, buf, x, shell=False):
        """Color the references of an expansion, which is a shell command
        if `shell`. A `$$` is the shell's `$` when it's in a shell command
        and no other reference holds it, or when the reference that holds
        it is a call of `shell`."""
        sp = spans(x)
        calls = {e[1]: bytes(buf.b[e[2]:e[3]]) for e in x.events if e[0] == "F"}
        args = []  # The open calls, as [end, name, args].
        for e in x.events:
            tag = e[0]
            if tag == "D":
                holders = [(a, t) for a, t in sp if a < e[1] and e[1] + 2 <= t]
                if holders:
                    inner = max(holders)
                    shell_text = calls.get(inner[0]) == b"shell"
                else:
                    shell_text = shell
                if not shell_text:
                    self.x.emit(buf, e[1], e[1] + 2, "Escape")
            elif tag == "R":
                self.reference(buf, e, sp)
            elif tag == "F":
                p, s, t, end = e[1:]
                self.x.emit(buf, p, p + 2, "Punctuation")
                self.x.emit(buf, s, t, "Keyword")
                if buf.at(end - 1) in b")}":
                    self.x.emit(buf, end - 1, end, "Punctuation")
                while args and args[-1][0] <= p:
                    args.pop()
                args.append([end, bytes(buf.b[s:t]), []])
            elif tag == "A":
                s, t = e[1:]
                while args and args[-1][0] <= s:
                    args.pop()
                call = args[-1]
                n = len(call[2])
                if n > 0:
                    self.x.emit(buf, s - 1, s, "Punctuation")
                call[2].append((s, t))
                name = call[1]
                if (name in (b"foreach", b"let", b"call") and n == 0) or name in (
                    b"value", b"origin", b"flavor",
                ):
                    self.word_names(buf, s, t, sp)
                if name == b"shell":
                    self.script(buf, s, t, sp, None)

    def reference(self, buf, e, sp):
        p, end, s, t, colon, eq = e[1:]
        if buf.at(p + 1) not in b"({":
            self.x.emit(buf, p, p + 1, "Punctuation")
            k = p + 2
            while k < len(buf) and buf.b[k] & 0xC0 == 0x80:
                k += 1
            self.x.emit(buf, p + 1, k, "Identifier")
            return
        close = ord(")") if buf.b[p + 1] == ord("(") else ord("}")
        self.x.emit(buf, p, p + 2, "Punctuation")
        if t < end and buf.b[t] == close:
            self.x.emit(buf, t, t + 1, "Punctuation")
        inner = [q for q in sp if s <= q[0] and q[1] <= t]
        if colon == -2:
            colon = eq = -1
            for a, b in literal_runs(s, t, inner):
                for k in range(a, b):
                    if colon < 0 and buf.b[k] == ord(":"):
                        colon = k
                    elif colon >= 0 and eq < 0 and buf.b[k] == ord("="):
                        eq = k
            if eq < 0:
                colon = -1

        # make expands the name when it has a `$` and the reference ends
        # at the parenthesis that matches. A `$` at the end of it is then
        # only a `$`.
        expanded = b"$" in buf.b[s:t] and end == t + 1

        def ident(a, b):
            if any(c in SPACE for c in buf.b[a:b]):
                return
            for x, y in name_runs(buf, a, b, inner, t if expanded else -1):
                self.x.emit(buf, x, y, "Identifier")

        if colon >= 0 and eq >= 0:
            ident(s, colon)
            self.x.emit(buf, colon, colon + 1, "Operator")
            self.x.emit(buf, eq, eq + 1, "Operator")
        else:
            ident(s, t)

    def word_names(self, buf, a, e, sp):
        """Color the names in `a` to `e`, one in each word."""
        for s, t in self.words(buf, a, e, sp):
            for x, y in name_runs(buf, s, t, sp, e):
                self.x.emit(buf, x, y, "Identifier")

    def words(self, buf, a, e, sp, stops=b""):
        out = []
        k = a
        starts = {s: t for s, t in top_level(sp, a, e)}
        while k < e:
            if buf.b[k] in SPACE or buf.b[k] in stops:
                k += 1
                continue
            s = k
            while k < e and buf.b[k] not in SPACE and buf.b[k] not in stops:
                if k in starts:
                    k = starts[k]
                elif stops and buf.b[k] == ord("\\") and k + 1 < e:
                    k += 2
                else:
                    k += 1
            out.append((s, min(k, e)))
        return out

    def names(self, buf, a, e, x):
        self.refs(buf, x)
        self.word_names(buf, a, e, spans(x))

    def name(self, buf, a, e, x):
        self.refs(buf, x)
        for s, t in name_runs(buf, a, e, spans(x), e):
            self.x.emit(buf, s, t, "Identifier")

    # Assignments -----------------------------------------------------

    def modifiers(self, buf, a, e):
        for s, t in self.words(buf, a, e, []):
            self.x.emit(buf, s, t, "Keyword")

    def assignment(self, col):
        e = self.ev.next()
        if e[0] == "UNDEFINE":
            p = int(e[1])
            words = self.words(col, 0, p, [])
            self.modifiers(col, 0, words[-1][0])
            self.x.emit(col, *words[-1], "Keyword")
            x = read_expansion(self.ev, "col", col)
            self.names(col, p, len(col), x)
            return
        if e[0] == "DEFINE":
            p, name, after, length = map(int, e[1:])
            words = self.words(col, 0, p, [])
            self.modifiers(col, 0, words[-1][0])
            self.x.emit(col, *words[-1], "Keyword")
            if name >= 0:
                x = read_expansion(self.ev, "col", col)
                t = name + length
                while t > name and col.b[t - 1] in SPACE:
                    t -= 1
                self.name(col, p, t, x)
                op = next_token(col.b, name + length)
                self.x.emit(col, op, after, "Operator")
                self.refs(col, read_expansion(self.ev, "col", col))
            else:
                x = read_expansion(self.ev, "col", col)
                t = len(col)
                while t > p and col.b[t - 1] in SPACE:
                    t -= 1
                if any(c in SPACE for c in col.b[p:t]):
                    self.refs(col, x)
                else:
                    self.name(col, p, t, x)
            self.define_body()
            return
        p = int(e[1])
        self.modifiers(col, 0, p)
        _, s, length, after = self.ev.take("VAR")
        s, length, after = int(s), int(length), int(after)
        self.name(col, s, s + length, read_expansion(self.ev, "col", col))
        op = next_token(col.b, s + length)
        self.x.emit(col, op, after, "Operator")
        x = read_expansion(self.ev, "col", col)
        name = bytes(col.b[s:s + length])
        value = bytes(col.b[x.start:])
        if col.b[op] == ord("!"):
            self.refs(col, x, True)
            self.script(col, x.start, x.start + x.length, spans(x), None)
        else:
            self.refs(col, x)
        if name == b".RECIPEPREFIX" and b"$" not in value and col.b[op] != ord("!"):
            self.prefix = value[0] if value else ord("\t")
        if name == b"SHELL":
            self.x.shell_set = True

    def define_body(self):
        body = Buf()
        lines = 0
        levels = 1
        while True:
            raw, end = self.line()
            line, escapes = collapse(raw)
            e = self.ev.peek()
            word = None
            if e[0] == "DNEST":
                self.ev.next()
                levels += 1
                p = int(e[1])
                word = (p, p + 6)
            elif e[0] == "DENDEF":
                self.ev.next()
                levels -= 1
                p = int(e[1])
                word = (p, p + 5)
                c, esc = find_map_unquote(line, p + 5, b"#", True)
                escapes += esc
                if c is not None:
                    self.x.tokens.append((line.src[c], end, "Comment"))
                    del line.b[c:]
                    del line.src[c:]
                # Text after endef is an error.
                self.x.skip(line, p + 5, len(line))
            if bytes(line.b) != self.ev.hex("DLINE"):
                raise Mismatch(f"DLINE differs at {raw.src[:1]}")
            self.x.emit_src(escapes, "Escape")
            if word:
                self.x.emit(line, *word, "Keyword")
            if levels == 0:
                break
            if lines:
                body.push(ord("\n"), NOWHERE)
            lines += 1
            body.extend(line)
        if bytes(body.b) != self.ev.hex("DBODY"):
            raise Mismatch("DBODY differs")
        self.refs(body, read_expansion(self.ev, "def", body))

    # Conditionals ----------------------------------------------------

    def conditional(self, col):
        e = self.ev.take("COND")
        s, t = int(e[1]), int(e[2])
        self.x.emit(col, s, t, "Keyword")
        word = bytes(col.b[s:t])
        p = next_token(col.b, t)
        if word == b"endif":
            self.x.skip(col, p, len(col))
        elif word == b"else":
            nxt = self.ev.peek()
            if nxt is not None and nxt[0] == "COND":
                self.conditional(col)
            else:
                self.x.skip(col, p, len(col))
        elif word in (b"ifdef", b"ifndef"):
            x = read_expansion(self.ev, "col", col)
            self.refs(col, x)
            words = self.words(col, x.start, x.start + x.length, spans(x))
            if words:
                for a, b in name_runs(col, *words[0], spans(x), x.start + x.length):
                    self.x.emit(col, a, b, "Identifier")
        else:
            x1 = read_expansion(self.ev, "col", col)
            q = self.ev.take("CONDQ")
            op, s1, e1, mid, s2, e2, close = map(int, q[1:])
            x2 = read_expansion(self.ev, "col", col)
            self.refs(col, x1)
            self.refs(col, x2)
            if col.b[op] == ord("("):
                self.x.emit(col, op, op + 1, "Punctuation")
                self.x.emit(col, mid, mid + 1, "Punctuation")
                self.x.emit(col, close, close + 1, "Punctuation")
            else:
                for a, b in literal_runs(op, mid + 1, spans(x1)):
                    self.x.emit(col, a, b, "String")
                if col.b[close] in b"\"'":
                    for a, b in literal_runs(s2 - 1, close + 1, spans(x2)):
                        self.x.emit(col, a, b, "String")
                else:
                    self.x.emit(col, close, close + 1, "Punctuation")
            self.x.skip(col, close + 1, len(col))

    # Rules -----------------------------------------------------------

    def rule_line(self, raw, end):
        # A file that ends right after a line continuation leaves its line
        # feed in the line, which the shell's colors can cover.
        stop = max(end, raw.src[-1] + 1) if raw.src else end
        self.ev.take("RULE")
        cut = self.ev.take("CUT")
        line = raw.slice(0)
        c, quotes = find_map_unquote(line, 0, b";#", True)
        if bytes(line.b) != self.ev.hex("RAW2"):
            raise Mismatch("RAW2 differs")
        if (c is None) != (cut[1] == "-") or (c is not None and c != int(cut[2])):
            raise Mismatch("CUT differs")
        command = None
        semi = None
        if c is not None:
            if line.b[c] == ord("#"):
                self.x.tokens.append((line.src[c], end, "Comment"))
            else:
                semi = line.src[c]
                command = line.slice(c + 1)
            del line.b[c:]
            del line.src[c:]
        head, joins = collapse(line)
        if bytes(head.b) != self.ev.hex("RL"):
            raise Mismatch("RL differs")
        self.x.emit_src(joins, "Escape")
        e = self.ev.peek()
        if e[0] == "EOL":
            self.ev.next()
            self.x.skip_src(raw.src[0] if raw.src else end, stop)
            return
        if e[0] == "NOTARGETS":
            self.ev.next()
            self.x.skip_src(raw.src[0], stop)
            self.ignored = True
            return
        words = []
        while self.ev.peek()[0] == "TWORD":
            _, s, n = self.ev.next()
            s, n = int(s), int(n)
            words.append((s, s + n, read_expansion(self.ev, "rl", head)))
            if self.ev.peek()[0] == "SEMI1":
                # A `\;` that the first pass took the backslash out of
                # ends the line here.
                cut = s + int(self.ev.next()[1])
                s, _, x = words.pop()
                x.events = [e for e in x.events if e[1] < cut]
                if cut > s:
                    words.append((s, cut, x))
        e = self.ev.next()
        if e[0] in ("EMPTY", "NOSEP"):
            for s, t, x in words:
                self.target(head, s, t, x)
            if command is not None:
                self.x.skip_src(semi, stop)
            return
        if e[0] != "COLON":
            raise Mismatch(f"unexpected event {e}")
        colon, n = int(e[1]), int(e[2])
        for s, t, x in words:
            if s <= colon < t:
                if s < colon:
                    self.target(head, s, colon, x)
            else:
                self.target(head, s, t, x)
        self.x.emit(head, colon, colon + n, "Operator")
        after = colon + n
        e = self.ev.peek()
        if e[0] == "NOFILES":
            self.ev.next()
            self.x.skip_src(head.src[after - 1] + 1, stop)
            self.ignored = True
            return
        if e[0] == "TARGETVAR":
            self.ev.next()
            d = int(e[1])
            self.modifiers(head, after, d)
            _, s, length, op_end = self.ev.take("VAR")
            s, length, op_end = int(s), int(length), int(op_end)
            self.name(head, s, s + length, read_expansion(self.ev, "rl", head))
            op = next_token(head.b, s + length)
            self.x.emit(head, op, op_end, "Operator")
            start = head.src[colon]
            self.x.emit_src([q for q in quotes if q > start], "Escape")
            value = head.slice(next_token(head.b, op_end))
            if command is not None:
                value.push(ord(";"), semi)
                cmd, j = collapse(command)
                value.extend(cmd)
                self.x.emit_src(j, "Escape")
            if bytes(value.b) != self.ev.hex("TV"):
                raise Mismatch("TV differs")
            x = read_expansion(self.ev, "tv", value)
            if head.b[op] == ord("!"):
                self.refs(value, x, True)
                self.script(value, 0, len(value), spans(x), None)
            else:
                self.refs(value, x)
            return
        self.ev.take("PREREQS")
        rl2 = head.slice(0)
        _, esc = find_map_unquote(rl2, after, b"=", False)
        if bytes(rl2.b) != self.ev.hex("RL2"):
            raise Mismatch("RL2 differs")
        x = read_expansion(self.ev, "rl", rl2)
        self.refs(rl2, x)
        static = None
        cut2 = None
        if self.ev.peek() is not None and self.ev.peek()[0] == "SEMI2":
            cut2 = x.start + int(self.ev.next()[1])
        if self.ev.peek() is not None and self.ev.peek()[0] == "STATIC":
            static = x.start + int(self.ev.next()[1])
        # Word splitting is tergi's, in `head`, with the references that
        # make found.
        at = {s: k for k, s in enumerate(head.src) if s != NOWHERE}
        sp = []
        for a, b in spans(x):
            sa, sb = rl2.src[a], rl2.src[b - 1]
            if sa in at and sb in at:
                sp.append((at[sa], at[sb] + 1))
        limit = len(head)
        known = True
        if cut2 is not None:
            # make expanded the recipe after this `;` once already, so the
            # check can't follow its text.
            limit = at[rl2.src[cut2]]
            self.x.emit(head, limit, limit + 1, "Punctuation")
            self.x.skip(head, limit + 1, len(head), end)
            known = False
        if static is not None:
            k = at[rl2.src[static]]
            self.prerequisites(head, after, k, sp)
            self.x.emit(head, k, k + 1, "Operator")
            self.prerequisites(head, k + 1, limit, sp)
        else:
            self.prerequisites(head, after, limit, sp)
        lines = []
        if command is not None:
            self.x.tokens.append((semi, semi + 1, "Punctuation"))
            lines.append(command)
        self.rule = (self.prefix, lines, known)

    def target(self, buf, s, t, x):
        if b"$" in buf.b[s:t]:
            self.refs(buf, x)
        elif bytes(buf.b[s:t]) in SPECIAL_TARGETS:
            self.x.emit(buf, s, t, "Keyword")
        else:
            self.x.emit(buf, s, t, "Identifier")

    def prerequisites(self, buf, a, e, sp):
        """tergi's words: they end at spaces and `|`, which starts the
        order-only prerequisites, but not in references or after a
        backslash."""
        starts = {s: t for s, t in top_level(sp, a, e)}
        k = a
        while k < e:
            c = buf.b[k]
            if c in SPACE:
                k += 1
                continue
            if c == ord("|"):
                self.x.emit(buf, k, k + 1, "Operator")
                k += 1
                continue
            s = k
            refs = False
            while k < e:
                c = buf.b[k]
                if c == ord("$"):
                    refs = True
                    k = starts.get(k, k + 1)
                    continue
                if c == ord("\\") and k + 1 < e and buf.b[k + 1] != ord("$"):
                    k += 2
                    continue
                if c in SPACE or c == ord("|"):
                    break
                k += 1
            if refs:
                continue
            if bytes(buf.b[s:k]) == b".WAIT":
                self.x.emit(buf, s, k, "Keyword")
            else:
                self.x.emit(buf, s, k, "Identifier")

    # Recipes ---------------------------------------------------------

    def recipes(self):
        oneshell = self.ev.take("ONESHELL")[1] == "1"
        for prefix, lines, known in self.recorded:
            if not known:
                self.ev.take("CMDS")
                while self.ev.peek() is not None and self.ev.peek()[0] == "RCP":
                    self.ev.next()
                    read_expansion(self.ev, "rcp", None)
                continue
            commands = Buf()
            for line in lines:
                commands.extend(line)
                commands.push(ord("\n"), NOWHERE)
            if bytes(commands.b) != self.ev.hex("CMDS"):
                raise Mismatch("CMDS differs")
            # In .ONESHELL, the whole recipe is one line.
            pieces = [commands.slice(0, len(commands) - 1)] if oneshell else chop(commands)
            for piece in pieces:
                text = self.ev.hex("RCP")
                x = read_expansion(self.ev, "rcp", None)
                self.recipe_line(piece, text, x, prefix, oneshell)

    def recipe_line(self, piece, text, x, prefix, oneshell):
        k = 0
        while k < len(piece) and (piece.b[k] in BLANK or piece.b[k] in b"@-+"):
            if piece.b[k] not in BLANK:
                self.x.emit(piece, k, k + 1, "Operator")
            k += 1
        line, escapes = collapse_in_refs(piece)
        if bytes(line.b) != text:
            raise Mismatch("RCP differs")
        self.x.emit_src(escapes, "Escape")
        self.refs(line, x, True)
        self.script(line, k, len(line), spans(x), (prefix, oneshell))

    def script(self, buf, a, e, sp, recipe):
        """The shell command in `a` to `e` of `buf`, as tergi gives it to
        the shell lexer."""
        if self.x.shell_set:
            self.x.skip(buf, a, e)
            return
        out = bytearray()
        pieces = []
        flags = []

        def add(c, src, n):
            at = len(out)
            out.extend(c)
            if (pieces and src != NOWHERE and pieces[-1][2] != NOWHERE
                    and pieces[-1][0] + pieces[-1][1] == at and pieces[-1][1] == pieces[-1][3]
                    and n == len(c) and pieces[-1][2] + pieces[-1][3] == src):
                pieces[-1][1] += len(c)
                pieces[-1][3] += len(c)
            else:
                pieces.append([at, len(c), src, n])

        top = {s: t for s, t in top_level(sp, a, e)}
        k = a
        escaped = False
        while k < e:
            c = buf.b[k]
            if k in top:
                t = top[k]
                if t == k + 2 and buf.b[k + 1] == ord("$"):
                    src = buf.src[k]
                    n = 2 if src != NOWHERE and buf.src[k + 1] == src + 1 else 1
                    add(b"$", src, n)
                else:
                    add(b"x", NOWHERE, 0)
                k = t
                while k < e and buf.b[k] & 0xC0 == 0x80:
                    k += 1
                escaped = False
                continue
            add(bytes([c]), buf.src[k], 1)
            k += 1
            if c == ord("\n") and recipe is not None:
                prefix, oneshell = recipe
                if k < e and buf.b[k] == prefix:
                    k += 1
                if oneshell and not escaped:
                    while k < e and (buf.b[k] in BLANK or buf.b[k] in b"@-+"):
                        if buf.b[k] not in BLANK and buf.src[k] != NOWHERE:
                            flags.append(buf.src[k])
                        k += 1
            escaped = c == ord("\\") and not escaped
        self.x.emit_src(flags, "Operator")
        self.x.scripts.append((bytes(out), pieces))


def interpret(text, log):
    events = [line.split(" ") for line in log.decode().splitlines()]
    lexer = Lexer(text, events)
    lexer.run()
    return lexer.x


# ---------------------------------------------------------------------
# Random makefiles.

WORDS = [
    "a", "b", "x", "obj", "$(a)", "${b}", "$x", "$@", "$<", "$$", "$$x",
    "$(a:.c=.o)", "$(a:%=%.o)", "$(subst a,b,c)", "$(foreach v,a b,$(v))",
    "$(shell echo a)", "$(if $(a),b,c)", "$(call f,a,b)", "$(info a)",
    "$(eval a := b)", "$(value a)", "$(patsubst %.c,%.o,$(a))", "$($(a)_b)",
    "$(a $(b))", "$(origin a)", "%.o", "%.c", ".PHONY", ".WAIT", ".SUFFIXES",
    ".ONESHELL", "export", "unexport", "override", "private", "define",
    "endef", "undefine", "include", "-include", "vpath", "ifeq", "ifneq",
    "ifdef", "ifndef", "else", "endif", "echo", "'a b'", '"a $$b"', "$(",
    "${", "a,b", "é",
]
PIECES = [
    " ", " ", " ", "\t", ":", "::", "&:", "|", ";", "=", ":=", "::=", ":::=",
    "+=", "?=", "!=", "#", "# c", "\\", "\\\n", "\\\\", "\\#", "\\:", "\\;",
    "(", ")", "{", "}", ",", "'", '"', "@", "-", "+", "$", "\\ ", "\r",
]


def random_line(r):
    shape = r.random()
    w = lambda: r.choice(WORDS)
    if shape < 0.15:
        return f"{w()} {r.choice(['=', ':=', '+=', '?=', '!=', '::='])} {w()} {w()}"
    if shape < 0.3:
        return f"{w()} {w()}: {w()} {w()}" + r.choice(["", " | b", "; echo $@", " # c"])
    if shape < 0.45:
        return "\t" + r.choice(["@", "-", "+", ""]) + " ".join(w() for _ in range(r.randint(0, 4)))
    if shape < 0.5:
        return f"{w()}: {r.choice(['', 'export ', 'override '])}{w()} = {w()}"
    if shape < 0.55:
        return f"%.o: %.c {w()}"
    parts = []
    for _ in range(r.randint(1, 10)):
        parts.append(w() if r.random() < 0.5 else r.choice(PIECES))
    return "".join(parts)


def random_text(r):
    lines = []
    depth = []
    for _ in range(r.randint(1, 12)):
        shape = r.random()
        if shape < 0.1:
            cond = r.choice(["ifeq (a,$(b))", "ifneq '$(a)' \"b\"", "ifdef a", "ifndef $(a)",
                             'ifeq "a" "b"', "ifeq ($(a), $(b))"])
            lines.append(cond)
            depth.append("if")
        elif shape < 0.15 and depth and depth[-1] == "if":
            lines.append(r.choice(["else", "else ifdef b", "else ifeq (a,b)"]))
        elif shape < 0.2 and depth and depth[-1] == "if":
            depth.pop()
            lines.append(r.choice(["endif", "endif # c"]))
        elif shape < 0.25:
            lines.append(r.choice(["define a", "define a =", "override define b :=", "define $(a)"]))
            for _ in range(r.randint(0, 3)):
                lines.append(random_line(r))
            lines.append(r.choice(["endef", "endef # c", "  endef"]))
        else:
            lines.append(random_line(r))
    for d in reversed(depth):
        lines.append("endif")
    sep = r.choice(["\n", "\n", "\r\n"])
    return sep.join(lines) + r.choice(["", sep])


# ---------------------------------------------------------------------
# prepare and compare.

def is_makefile(name):
    return (
        name in ("Makefile", "makefile", "GNUmakefile", "Kbuild")
        or name.startswith("Makefile.")
        or name.startswith("GNUmakefile.")
        or name.rsplit(".", 1)[-1] in ("mk", "mak", "make") and "." in name
    )


def run_make(work, path, log):
    try:
        run = subprocess.run(
            ["make-tokens", "-r", "-R", "-f", str(path)],
            cwd=work / "empty",
            env={"PATH": "/usr/local/bin:/usr/bin:/bin", "TERGI_MAKE_LOG": str(log)},
            capture_output=True,
            timeout=30,
        )
    except subprocess.TimeoutExpired:
        return False
    return run.returncode == 0


def prepare_one(job):
    """Run make on one file, and work out what tergi should color."""
    work, n, path = job
    log = work / "logs" / f"{n}.log"
    if not run_make(work, path, log):
        return None
    try:
        x = interpret(path.read_bytes(), log.read_bytes())
    except Mismatch as e:
        return (path, None, str(e))
    except Exception as e:  # A bug in this script.
        return (path, None, f"{type(e).__name__}: {e}")
    return (path, x, None)


def prepare(work):
    seed = int(os.environ.get("SEED") or 1)
    cases = int(os.environ.get("CASES") or 20000)
    corpus = work / "corpus"
    if not corpus.exists():
        tmp = work / "corpus.tmp"
        shutil.rmtree(tmp, ignore_errors=True)
        subprocess.run(["cp", "-R", "--preserve=mode,timestamps", "/opt/corpus", str(tmp)], check=True)
        tmp.rename(corpus)
    files = sorted(p for p in corpus.rglob("*") if p.is_file() and is_makefile(p.name))
    randoms = work / "random"
    shutil.rmtree(randoms, ignore_errors=True)
    randoms.mkdir(parents=True)
    r = random.Random(f"make {seed}")
    generated = []
    for i in range(cases):
        p = randoms / f"{i}.mk"
        p.write_bytes(random_text(r).encode())
        generated.append(p)
    for d in ("logs", "scripts", "expect", "empty"):
        shutil.rmtree(work / d, ignore_errors=True)
        (work / d).mkdir()

    def usable(p):
        data = p.read_bytes()
        if b"\0" in data:
            return False
        try:
            data.decode()
        except UnicodeDecodeError:
            return False
        return True

    candidates = [p for p in files + generated if usable(p)]

    with concurrent.futures.ProcessPoolExecutor(os.cpu_count()) as pool:
        jobs = [(work, n, p) for n, p in enumerate(candidates)]
        results = list(pool.map(prepare_one, jobs, chunksize=64))

    lines = []
    index = []
    problems = 0
    kept = {"corpus": 0, "random": 0}
    for res in results:
        if res is None:
            continue
        path, x, problem = res
        if problem:
            problems += 1
            if problems <= 20:
                print(f"{path}: the check can't follow make: {problem}")
            continue
        kind = "random" if randoms in path.parents else "corpus"
        kept[kind] += 1
        n = len(index)
        scripts = []
        for k, (text, pieces) in enumerate(x.scripts):
            sp = work / "scripts" / f"{n}-{k}.sh"
            sp.write_bytes(text)
            scripts.append((len(lines) + 1 + k, pieces))
        (work / "expect" / f"{n}.json").write_text(json.dumps({
            "tokens": x.tokens, "skips": x.skips, "scripts": scripts,
        }))
        index.append({"path": str(path), "line": len(lines)})
        lines.append(f"Makefile\t{path}")
        for k in range(len(x.scripts)):
            lines.append(f"Shell\t{work / 'scripts' / f'{n}-{k}.sh'}")
    (work / "files.txt").write_text("".join(line + "\n" for line in lines))
    (work / "index.json").write_text(json.dumps(index))
    print(f"{kept['corpus']} makefiles and {kept['random']} random texts that make reads, "
          f"of {len(files)} and {len(generated)}")
    if problems:
        sys.exit(f"the check couldn't follow make in {problems} files")


def read_tokens(path):
    out = []
    for line in path.read_text().splitlines():
        s, e, k = line.split(" ")
        out.append((int(s), int(e), k))
    return out


def merge(tokens):
    """Tokens as tergi pushes them: sorted, the first of two that overlap
    kept, and touching ones of a kind other than identifiers joined."""
    out = []
    last = 0
    for s, e, k in sorted(tokens, key=lambda t: t[0]):
        s = max(s, last)
        if s >= e:
            continue
        if out and out[-1][2] == k and k != "Identifier" and out[-1][1] == s:
            out[-1] = (out[-1][0], e, k)
        else:
            out.append((s, e, k))
        last = e
    return out


def compare(work):
    index = json.loads((work / "index.json").read_text())
    shown = 0
    bad = 0
    checked = 0
    for n, entry in enumerate(index):
        path = pathlib.Path(entry["path"])
        text = path.read_bytes()
        expect = json.loads((work / "expect" / f"{n}.json").read_text())
        got = read_tokens(work / "tokens" / f"{entry['line']}.tok")
        want = [tuple(t) for t in expect["tokens"]]
        for line, pieces in expect["scripts"]:
            for s, e, k in read_tokens(work / "tokens" / f"{line}.tok"):
                for at, length, src, src_len in pieces:
                    if at >= e or at + length <= s or src == NOWHERE:
                        continue
                    if length == src_len:
                        a, b = max(s, at), min(e, at + length)
                        want.append((src + a - at, src + b - at, k))
                    else:
                        want.append((src, src + src_len, k))
        want = merge(want)
        got = merge(got)
        skip = bytearray(len(text) + 1)
        for s, e in expect["skips"]:
            skip[s:e] = b"\1" * (e - s)

        def kinds(tokens):
            out = [None] * len(text)
            idents = set()
            for s, e, k in tokens:
                for i in range(s, min(e, len(text))):
                    out[i] = k
                if k == "Identifier" and not any(skip[s:e]):
                    idents.add((s, e))
            return out, idents

        wk, wi = kinds(want)
        gk, gi = kinds(got)
        diffs = [i for i in range(len(text)) if not skip[i] and wk[i] != gk[i]]
        idiffs = sorted(wi ^ gi)
        checked += 1
        if not diffs and not idiffs:
            continue
        bad += 1
        if shown < 40:
            shown += 1
            at = diffs[0] if diffs else idiffs[0][0]
            line = text.count(b"\n", 0, at) + 1
            ls = text.rfind(b"\n", 0, at) + 1
            le = text.find(b"\n", at)
            le = len(text) if le < 0 else le
            print(f"{path}:{line}: at byte {at - ls} of {text[ls:le]!r}")
            if diffs:
                print(f"    tergi: {gk[at]}, make: {wk[at]}")
            else:
                print(f"    identifier {idiffs[0]} only in {'make' if idiffs[0] in wi else 'tergi'}")
    print(f"{checked} files checked, {bad} with differences")
    if bad:
        sys.exit(1)


def main():
    if len(sys.argv) != 3 or sys.argv[1] not in ("prepare", "compare"):
        sys.exit(__doc__)
    work = pathlib.Path(sys.argv[2])
    if sys.argv[1] == "prepare":
        prepare(work)
    else:
        compare(work)


if __name__ == "__main__":
    main()
