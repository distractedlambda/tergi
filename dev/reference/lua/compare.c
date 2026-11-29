/* Checks tergi's tokens for Lua files against the lexer and parser of
   Lua 5.5. Usage: lua-compare <work>

   It reads <work>/files.txt and the tokens that tergi wrote to
   <work>/tokens. For each file, it runs Lua's lexer on its own to find
   every token and escape, and then the parser, to find which `global`s
   start a declaration and which tokens make up attributes. From those it
   works out which color each byte should get, and compares that with
   tergi's color for the byte. It also checks that each identifier starts
   and ends in the same place, since identifiers get their colors from
   their names.

   Lua stops at the first error. The bytes from the token where the lexer
   stopped on are left out. Where the parser stopped, the tokens from
   there on could be a `global` keyword or an attribute either way, so
   both colors pass. */

#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "lua.h"
#include "lauxlib.h"

#include "ldo.h"
#include "lexcheck.h"
#include "llex.h"
#include "lparser.h"
#include "lstate.h"
#include "lstring.h"
#include "ltable.h"
#include "lzio.h"

enum Kind {
  None,
  Comment,
  String,
  Escape,
  Number,
  Constant,
  Keyword,
  Type,
  Attribute,
  Lifetime,
  Operator,
  Punctuation,
  Identifier,
  NKINDS
};

static const char *const kind_names[NKINDS] = {
  "nothing", "Comment", "String", "Escape", "Number", "Constant", "Keyword",
  "Type", "Attribute", "Lifetime", "Operator", "Punctuation", "Identifier",
};

/* Only the first few disagreements are printed, so that one bug doesn't
   bury the others. */
#define MAX_SHOWN 40

typedef struct { size_t start, end; int token; } Tok;
typedef struct { size_t start, end; } Range;

enum Role { PLAIN, GLOBAL, ATTRIB };

/* What the hooks see of the file that's being read. */
static struct {
  enum { LEXING, PARSING } pass;
  /* The text that Lua reads, and where it is in the file. */
  const char *chunk;
  size_t len, base;
  /* Where the current token, space or comment started, and whether it
     has been read yet. */
  size_t mark;
  int marked;
  /* The tokens, from the lexer on its own. */
  Tok *toks;
  size_t ntoks, captoks;
  /* The comments, which are what the lexer skips other than spaces. */
  Range *comments;
  size_t ncomments, capcomments;
  /* The escapes in short strings. */
  Range *escs;
  size_t nescs, capescs;
  size_t esc_start;
  int in_esc;
  /* Set when the lexer reads a byte that only LuaJIT would take. */
  int stopped;
  /* How many tokens the parser has made current, and the first token of
     the last attribute it read, plus one. */
  size_t nexts, attrib;
  unsigned char *roles;
} st;

static void *grow(void *p, size_t *cap, size_t n, size_t size) {
  if (n < *cap) return p;
  *cap = *cap ? 2 * *cap : 256;
  p = realloc(p, *cap * size);
  if (!p) { perror("realloc"); exit(2); }
  return p;
}

/* Where the lexer's current character is in the file. */
static size_t pos(LexState *ls) {
  if (ls->current == EOZ) return st.base + st.len;
  return st.base + (size_t)(ls->z->p - st.chunk) - 1;
}

void lexcheck_mark(LexState *ls) {
  if (st.pass != LEXING) return;
  /* The loop went around again without a token, so it skipped a space
     or a comment, which starts with `-`. */
  if (st.marked && st.chunk[st.mark - st.base] == '-') {
    st.comments = grow(st.comments, &st.capcomments, st.ncomments,
                       sizeof *st.comments);
    st.comments[st.ncomments++] = (Range){st.mark, pos(ls)};
  }
  st.mark = pos(ls);
  st.marked = 1;
}

void lexcheck_token(LexState *ls, int token) {
  if (st.pass != LEXING) return;
  st.marked = 0;
  /* Lua returns other bytes as tokens of their own, which only the
     parser rejects. LuaJIT takes those above 0x7F in names, and so does
     tergi, so they end the check like an error. */
  if (token >= 0x80 && token <= 0xFF) {
    st.stopped = 1;
    /* A name that runs into the byte goes on in tergi, so it's left out
       too. */
    if (st.ntoks > 0 && st.toks[st.ntoks - 1].end == st.mark)
      st.mark = st.toks[st.ntoks - 1].start;
    return;
  }
  st.toks = grow(st.toks, &st.captoks, st.ntoks, sizeof *st.toks);
  st.toks[st.ntoks++] = (Tok){st.mark, pos(ls), token};
}

void lexcheck_esc(LexState *ls) {
  if (st.pass != LEXING) return;
  st.esc_start = pos(ls);
  st.in_esc = 1;
}

void lexcheck_str(LexState *ls) {
  if (st.pass != LEXING || !st.in_esc) return;
  st.escs = grow(st.escs, &st.capescs, st.nescs, sizeof *st.escs);
  st.escs[st.nescs++] = (Range){st.esc_start, pos(ls)};
  st.in_esc = 0;
}

void lexcheck_next(LexState *ls) {
  (void)ls;
  if (st.pass == PARSING) st.nexts++;
}

/* The current token is the one that the last call of luaX_next made
   current. */
static void set_role(size_t i, enum Role role) {
  if (i < st.ntoks) st.roles[i] = role;
}

void lexcheck_attrib(LexState *ls) {
  if (st.pass != PARSING || ls->t.token != '<') return;
  for (size_t i = 0; i < 3; i++) set_role(st.nexts - 1 + i, ATTRIB);
  st.attrib = st.nexts;
}

void lexcheck_global(LexState *ls) {
  (void)ls;
  if (st.pass == PARSING) set_role(st.nexts - 1, GLOBAL);
}

static const char *reader(lua_State *L, void *data, size_t *size) {
  int *done = data;
  (void)L;
  if (*done || st.len == 0) return NULL;
  *done = 1;
  *size = st.len;
  return st.chunk;
}

/* Runs the lexer on its own, as luaY_parser sets it up. */
static int lex_only(lua_State *L) {
  int done = 0;
  ZIO z;
  Mbuffer buff;
  Dyndata dyd;
  LexState ls;
  Table *anchor;
  TString *name;
  memset(&dyd, 0, sizeof dyd);
  luaZ_init(L, &z, reader, &done);
  luaZ_initbuffer(L, &buff);
  luaD_checkstack(L, 2);
  anchor = luaH_new(L);
  sethvalue2s(L, L->top.p++, anchor);
  name = luaS_new(L, "=lexcheck");
  setsvalue2s(L, L->top.p++, name);
  ls.h = anchor;
  ls.buff = &buff;
  ls.dyd = &dyd;
  luaX_setinput(L, &ls, &z, name, zgetc(&z));
  do luaX_next(&ls); while (ls.t.token != TK_EOS && !st.stopped);
  luaZ_freebuffer(L, &buff);
  return 0;
}

/* The results of reading one file. */
typedef struct {
  /* Where the lexer stopped, or the end of the file. */
  size_t lex_end;
  const char *lex_error;
  /* How many tokens the parser read before it stopped, or all of them. */
  size_t parsed;
  const char *parse_error;
} Read;

/* Reads `src` as luaL_loadfile would. Its errors are copied into
   `errors`, which must have room for two messages. */
static Read read_lua(const char *src, size_t len, char errors[2][256]) {
  Read r = {len, NULL, 0, NULL};
  size_t start = 0;
  int done = 0;
  lua_State *L = luaL_newstate();
  lua_gc(L, LUA_GCSTOP);
  /* luaL_loadfile skips a byte order mark, and then the first line if it
     starts with `#`, but keeps its line break. */
  if (len >= 3 && memcmp(src, "\xEF\xBB\xBF", 3) == 0) start = 3;
  if (start < len && src[start] == '#') {
    const char *nl = memchr(src + start, '\n', len - start);
    start = nl ? (size_t)(nl - src) : len;
  }
  st.chunk = src + start;
  st.len = len - start;
  st.base = start;
  st.ntoks = st.nescs = st.ncomments = 0;
  st.in_esc = st.stopped = st.marked = 0;
  st.mark = start;

  st.pass = LEXING;
  lua_pushcfunction(L, lex_only);
  if (lua_pcall(L, 0, 0, 0) != LUA_OK) {
    snprintf(errors[0], 256, "%s", lua_tostring(L, -1));
    r.lex_error = errors[0];
    r.lex_end = st.mark;
    lua_pop(L, 1);
  } else if (st.stopped) {
    snprintf(errors[0], 256, "a byte that isn't ASCII outside a string");
    r.lex_error = errors[0];
    r.lex_end = st.mark;
  }

  st.pass = PARSING;
  st.nexts = st.attrib = 0;
  st.roles = calloc(st.ntoks + 1, 1);
  if (lua_load(L, reader, &done, "=lexcheck", "t") != LUA_OK) {
    snprintf(errors[1], 256, "%s", lua_tostring(L, -1));
    r.parse_error = errors[1];
    r.parsed = st.nexts ? st.nexts - 1 : 0;
    /* The parser stopped inside an attribute, which then isn't one. */
    if (st.attrib && st.attrib + 1 >= r.parsed) r.parsed = st.attrib - 1;
  } else {
    r.parsed = st.ntoks;
  }
  /* Whether the last token before an error is `global` or part of an
     attribute depends on the tokens after it, which differ there. */
  if (r.lex_error) {
    size_t before = 0;
    while (before < st.ntoks && st.toks[before].start < r.lex_end) before++;
    if (before > 0 && r.parsed > before - 1) r.parsed = before - 1;
  }
  lua_close(L);
  return r;
}

/* The color of a token, other than its role. */
static enum Kind token_kind(const Tok *t) {
  switch (t->token) {
    case TK_NAME: return Identifier;
    case TK_TRUE: case TK_FALSE: case TK_NIL: case TK_DOTS: return Constant;
    case TK_STRING: return String;
    case TK_INT: case TK_FLT: return Number;
    case TK_CONCAT: case TK_EQ: case TK_GE: case TK_LE: case TK_NE:
    case TK_SHL: case TK_SHR: case TK_IDIV:
      return Operator;
    case TK_DBCOLON: return Punctuation;
    default:
      if (t->token >= FIRST_RESERVED) return Keyword;
      if (strchr("+-*/%^#&~|<>=", t->token)) return Operator;
      if (strchr("(){}[];:,.", t->token)) return Punctuation;
      /* Bytes that only the parser rejects, such as `$`. */
      return None;
  }
}

static char *read_file(const char *path, size_t *len) {
  FILE *f = fopen(path, "rb");
  char *buf;
  long n;
  if (!f) return NULL;
  fseek(f, 0, SEEK_END);
  n = ftell(f);
  fseek(f, 0, SEEK_SET);
  buf = malloc((size_t)n + 1);
  if (fread(buf, 1, (size_t)n, f) != (size_t)n) { perror(path); exit(2); }
  fclose(f);
  buf[n] = 0;
  *len = (size_t)n;
  return buf;
}

static int is_utf8(const unsigned char *s, size_t len) {
  size_t i = 0;
  while (i < len) {
    unsigned c = s[i];
    size_t n;
    uint32_t cp;
    if (c < 0x80) { i++; continue; }
    if (c >= 0xC2 && c <= 0xDF) { n = 1; cp = c & 0x1F; }
    else if (c >= 0xE0 && c <= 0xEF) { n = 2; cp = c & 0x0F; }
    else if (c >= 0xF0 && c <= 0xF4) { n = 3; cp = c & 0x07; }
    else return 0;
    if (i + n >= len) return 0;
    for (size_t k = 1; k <= n; k++) {
      if ((s[i + k] & 0xC0) != 0x80) return 0;
      cp = cp << 6 | (s[i + k] & 0x3F);
    }
    if ((n == 2 && (cp < 0x800 || (cp >= 0xD800 && cp <= 0xDFFF))) ||
        (n == 3 && (cp < 0x10000 || cp > 0x10FFFF)))
      return 0;
    i += n + 1;
  }
  return 1;
}

static int line_of(const char *src, size_t i) {
  int line = 1;
  for (size_t k = 0; k < i; k++) line += src[k] == '\n';
  return line;
}

static void show_line(const char *src, size_t len, size_t i) {
  size_t ls = i, le = i;
  while (ls > 0 && src[ls - 1] != '\n') ls--;
  while (le < len && src[le] != '\n') le++;
  printf("    %.*s\n", (int)(le - ls), src + ls);
}

int main(int argc, char **argv) {
  char path[4096], line[4096];
  FILE *list;
  size_t files = 0, bytes = 0, skipped = 0, bad = 0, bad_files = 0;
  size_t lex_stopped = 0, parse_stopped = 0, unchecked_bytes = 0;
  size_t globals = 0, attribs = 0, shown_errors = 0;
  int n;
  if (argc != 2) {
    fprintf(stderr, "usage: lua-compare <work>\n");
    return 2;
  }
  snprintf(path, sizeof path, "%s/files.txt", argv[1]);
  list = fopen(path, "r");
  if (!list) { perror(path); return 2; }

  for (n = 0; fgets(line, sizeof line, list); n++) {
    char *file = line, *tab, *src, *toks, *p;
    size_t len, tlen, bad_before = bad;
    enum Kind *want, *alt, *got;
    Range *want_ids, *got_ids;
    size_t nwant_ids = 0, ngot_ids = 0;
    char errors[2][256];
    Read r;
    line[strcspn(line, "\n")] = 0;
    if (!*line) continue;
    if ((tab = strchr(line, '\t'))) file = tab + 1;
    src = read_file(file, &len);
    if (!src) { perror(file); return 2; }
    snprintf(path, sizeof path, "%s/tokens/%d.tok", argv[1], n);
    toks = read_file(path, &tlen);
    if (!toks) {
      /* tergi only lexes UTF-8, so it writes no tokens for other files. */
      if (is_utf8((unsigned char *)src, len)) {
        printf("%s: tergi wrote no tokens for it\n", file);
        bad++;
        bad_files++;
      } else {
        skipped++;
      }
      free(src);
      continue;
    }
    files++;
    bytes += len;

    r = read_lua(src, len, errors);
    want = calloc(len + 1, sizeof *want);
    alt = calloc(len + 1, sizeof *alt);
    got = calloc(len + 1, sizeof *got);
    want_ids = malloc((st.ntoks + 1) * sizeof *want_ids);
    got_ids = malloc((tlen / 4 + 1) * sizeof *got_ids);

    /* The first line that luaL_loadfile skips is a comment, apart from a
       byte order mark. */
    for (size_t i = 0; i < st.base; i++)
      if (src[i] != '\n' && !(i < 3 && st.base >= 3 &&
                              memcmp(src, "\xEF\xBB\xBF", 3) == 0))
        want[i] = Comment;
    for (size_t c = 0; c < st.ncomments; c++)
      for (size_t i = st.comments[c].start; i < st.comments[c].end; i++)
        want[i] = Comment;
    for (size_t t = 0; t < st.ntoks; t++) {
      const Tok *tok = &st.toks[t];
      enum Kind k = token_kind(tok), other = None;
      int is_global = tok->token == TK_NAME &&
                      tok->end - tok->start == 6 &&
                      memcmp(src + tok->start, "global", 6) == 0;
      if (t < r.parsed) {
        if (st.roles[t] == GLOBAL) { k = Keyword; globals++; }
        else if (st.roles[t] == ATTRIB) { k = Attribute; attribs++; }
      } else {
        /* The parser didn't get this far, so either is fine. */
        if (is_global) other = Keyword;
        else if (tok->token == TK_NAME || tok->token == '<' ||
                 tok->token == '>')
          other = Attribute;
      }
      for (size_t i = tok->start; i < tok->end; i++) {
        want[i] = k;
        alt[i] = other;
      }
      if (k == Identifier && other == None && tok->start < r.lex_end)
        want_ids[nwant_ids++] = (Range){tok->start, tok->end};
    }
    for (size_t e = 0; e < st.nescs; e++)
      for (size_t i = st.escs[e].start; i < st.escs[e].end && i < len; i++)
        want[i] = Escape;

    for (p = toks; *p;) {
      size_t s, e;
      char name[32];
      int used;
      enum Kind k = NKINDS;
      if (sscanf(p, "%zu %zu %31s%n", &s, &e, name, &used) != 3) {
        fprintf(stderr, "%s: bad token line\n", path);
        return 2;
      }
      p += used;
      while (*p == '\n') p++;
      for (int j = 0; j < NKINDS; j++)
        if (strcmp(name, kind_names[j]) == 0) k = j;
      if (k == NKINDS || s > e || e > len) {
        fprintf(stderr, "%s: bad token %zu %zu %s\n", path, s, e, name);
        return 2;
      }
      for (size_t i = s; i < e; i++) got[i] = k;
      /* An identifier where either color passes isn't checked. */
      if (k == Identifier && s < r.lex_end && alt[s] == None)
        got_ids[ngot_ids++] = (Range){s, e};
    }

    for (size_t i = 0; i < r.lex_end;) {
      if (got[i] == want[i] || (alt[i] != None && got[i] == alt[i])) {
        i++;
        continue;
      }
      bad++;
      if (bad <= MAX_SHOWN) {
        size_t ls = i;
        while (ls > 0 && src[ls - 1] != '\n') ls--;
        printf("%s:%d:%zu: Lua wants %s, tergi has %s\n", file,
               line_of(src, i), i - ls + 1, kind_names[want[i]],
               kind_names[got[i]]);
        show_line(src, len, i);
      }
      /* One disagreement per line is enough. */
      while (i < len && src[i] != '\n') i++;
      i++;
    }

    {
      size_t a = 0, b = 0;
      while (a < nwant_ids && b < ngot_ids &&
             want_ids[a].start == got_ids[b].start &&
             want_ids[a].end == got_ids[b].end) {
        a++;
        b++;
      }
      if (a < nwant_ids || b < ngot_ids) {
        bad++;
        if (bad <= MAX_SHOWN) {
          printf("%s: identifiers differ, Lua has %zu and tergi %zu", file,
                 nwant_ids, ngot_ids);
          if (a < nwant_ids && b < ngot_ids)
            printf(". The first difference is on line %d, where Lua has "
                   "\"%.*s\" and tergi \"%.*s\"",
                   line_of(src, want_ids[a].start),
                   (int)(want_ids[a].end - want_ids[a].start),
                   src + want_ids[a].start,
                   (int)(got_ids[b].end - got_ids[b].start),
                   src + got_ids[b].start);
          printf("\n");
        }
      }
    }

    if (r.lex_error) {
      lex_stopped++;
      unchecked_bytes += len - r.lex_end;
      if (getenv("SHOW_ERRORS") && shown_errors++ < MAX_SHOWN)
        printf("%s: Lua's lexer stopped at line %d: %s\n", file,
               line_of(src, r.lex_end), r.lex_error);
    }
    if (r.parse_error) parse_stopped++;
    if (bad > bad_before) bad_files++;
    free(want);
    free(alt);
    free(got);
    free(want_ids);
    free(got_ids);
    free(st.roles);
    free(src);
    free(toks);
  }

  printf("%zu files (%zu bytes) compared, %zu skipped because they aren't "
         "UTF-8\n", files, bytes, skipped);
  printf("Lua's lexer stopped early in %zu files, which leaves %zu bytes "
         "unchecked, and its parser in %zu\n",
         lex_stopped, unchecked_bytes, parse_stopped);
  printf("%zu global keywords and %zu tokens of attributes checked\n",
         globals, attribs);
  printf("%zu disagreements in %zu files\n", bad, bad_files);
  return bad > 0;
}
