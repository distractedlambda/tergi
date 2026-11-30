#!/usr/bin/env python3
"""Patches expat's source so that it reports where its tokens are.

Usage: instrument.py <expat's lib directory>

Each loop of the parser that reads a token, in the prolog and the DTD
(doProlog, with the role that xmlrole.c gives the token), in content
(doContent), in CDATA sections, in ignored conditional sections and
after the root element, logs the token's number and where it starts and
ends. storeAtts logs where the name and the value of each attribute of a
start tag are, and doProlog logs each reference to a parameter entity
that it doesn't know. Only tokens in the buffer that tergi_reset names are
logged, so the text of entities that the parser expands is left out.
compare reads the log through ctypes, with tergi_log and tergi_count.

Expat's tables of name characters follow the fourth edition of XML 1.0,
and tergi follows the fifth, which allows more characters in names. So
this also replaces the tests of characters past ASCII in names with the
fifth edition's NameStartChar and NameChar.

After a reference to a parameter entity that it doesn't read, such as
one declared in another file, expat stops storing the declarations of
entities and attribute lists, as XML 1.0 says a processor must, since
the entity could have declared them first. That would keep it from
expanding the parameter entities that the file declares after one, and
it would then stop at the first reference to one that changes how a
declaration reads. tergi doesn't expand any, but it looks at the values
of the parameter entities that a file declares, wherever they are. So
this makes expat go on storing declarations.

Every replacement must match the number of times given, so a new
version of expat that moves things fails here rather than logging the
wrong places.
"""

import pathlib
import sys

lib = pathlib.Path(sys.argv[1])


def patch(name, edits):
    path = lib / name
    text = path.read_text()
    for old, new, *count in edits:
        count = count[0] if count else 1
        if text.count(old) != count:
            sys.exit(f"{name}: {old!r} occurs {text.count(old)} times, not {count}")
        text = text.replace(old, new)
    path.write_text(text)


LOG = r"""
/* tergi: a log of the tokens in one buffer, five ints for each: what
   read it, the token, its role in the prolog, and its start and end as
   offsets into the buffer. */
static const char *tergi_base;
static size_t tergi_len;
static int *tergi_events;
static size_t tergi_n, tergi_cap;

__attribute__((visibility("default"))) void
tergi_reset(const char *base, size_t len) {
  tergi_base = base;
  tergi_len = len;
  tergi_n = 0;
}

__attribute__((visibility("default"))) const int *
tergi_log(void) {
  return tergi_events;
}

__attribute__((visibility("default"))) size_t
tergi_count(void) {
  return tergi_n / 5;
}

static void
tergi_event(int what, int tok, int role, const char *s, const char *e) {
  if (! tergi_base || ! s || ! e || s < tergi_base || e < s
      || e > tergi_base + tergi_len)
    return;
  if (tergi_n + 5 > tergi_cap) {
    tergi_cap = tergi_cap ? 2 * tergi_cap : 1 << 16;
    tergi_events = realloc(tergi_events, tergi_cap * sizeof(int));
    if (! tergi_events)
      abort();
  }
  tergi_events[tergi_n++] = what;
  tergi_events[tergi_n++] = tok;
  tergi_events[tergi_n++] = role;
  tergi_events[tergi_n++] = (int)(s - tergi_base);
  tergi_events[tergi_n++] = (int)(e - tergi_base);
}
"""

patch(
    "xmlparse.c",
    [
        ('#include "xmlrole.h"\n', '#include "xmlrole.h"\n' + LOG),
        # doProlog, after the role of each token is known.
        (
            "    role = XmlTokenRole(&parser->m_prologState, tok, s, next, enc);\n",
            "    role = XmlTokenRole(&parser->m_prologState, tok, s, next, enc);\n"
            "    tergi_event(1, tok, role, s, next);\n",
        ),
        # doContent.
        (
            "    const char *next = s; /* XmlContentTok doesn't always set the last arg */\n"
            "    int tok = XmlContentTok(enc, s, end, &next);\n",
            "    const char *next = s; /* XmlContentTok doesn't always set the last arg */\n"
            "    int tok = XmlContentTok(enc, s, end, &next);\n"
            "    tergi_event(2, tok, 0, s, next);\n",
        ),
        # doCdataSection.
        (
            "    int tok = XmlCdataSectionTok(enc, s, end, &next);\n",
            "    int tok = XmlCdataSectionTok(enc, s, end, &next);\n"
            "    tergi_event(3, tok, 0, s, next);\n",
        ),
        # doIgnoreSection.
        (
            "  tok = XmlIgnoreSectionTok(enc, s, end, &next);\n",
            "  tok = XmlIgnoreSectionTok(enc, s, end, &next);\n"
            "  tergi_event(4, tok, 0, s, next);\n",
        ),
        # epilogProcessor.
        (
            "    const char *next = NULL;\n"
            "    int tok = XmlPrologTok(parser->m_encoding, s, end, &next);\n",
            "    const char *next = NULL;\n"
            "    int tok = XmlPrologTok(parser->m_encoding, s, end, &next);\n"
            "    tergi_event(5, tok, 0, s, next);\n",
        ),
        # storeAtts, once the tokenizer has found the attributes, and
        # before their entries are reused for the application's list.
        (
            "  const XML_Char **const appAtts = (const XML_Char **)parser->m_atts;\n",
            "  for (size_t i = 0; i < n; i++) {\n"
            "    const ATTRIBUTE *a = &parser->m_atts[i];\n"
            "    tergi_event(6, 0, 0, a->name, a->name + XmlNameLength(enc, a->name));\n"
            "    tergi_event(7, a->normalized, 0, a->valuePtr, a->valueEnd);\n"
            "  }\n"
            "  const XML_Char **const appAtts = (const XML_Char **)parser->m_atts;\n",
        ),
        # A reference to a parameter entity that the parser doesn't know.
        (
            "        } else if (! entity) {\n"
            "          dtd->keepProcessing = dtd->standalone;\n"
            "          /* cannot report skipped entities in declarations */\n",
            "        } else if (! entity) {\n"
            "          tergi_event(8, tok, role, s, next);\n"
            "          dtd->keepProcessing = dtd->standalone;\n"
            "          /* cannot report skipped entities in declarations */\n",
        ),
        (
            "dtd->keepProcessing = dtd->standalone;",
            "dtd->keepProcessing = XML_TRUE; /* tergi */",
            7,
        ),
    ],
)

NAMES = r"""
/* tergi: NameStartChar and NameChar of XML 1.0 (Fifth Edition), for
   the characters past ASCII. */
static unsigned
tergi_decode(const char *p, int n) {
  const unsigned char *u = (const unsigned char *)p;
  switch (n) {
  case 2:
    return ((u[0] & 0x1Fu) << 6) | (u[1] & 0x3Fu);
  case 3:
    return ((u[0] & 0x0Fu) << 12) | ((u[1] & 0x3Fu) << 6) | (u[2] & 0x3Fu);
  default:
    return ((u[0] & 0x07u) << 18) | ((u[1] & 0x3Fu) << 12)
           | ((u[2] & 0x3Fu) << 6) | (u[3] & 0x3Fu);
  }
}

static int
tergi_nmstrt(unsigned c) {
  return (c >= 0xC0 && c <= 0xD6) || (c >= 0xD8 && c <= 0xF6)
         || (c >= 0xF8 && c <= 0x2FF) || (c >= 0x370 && c <= 0x37D)
         || (c >= 0x37F && c <= 0x1FFF) || (c >= 0x200C && c <= 0x200D)
         || (c >= 0x2070 && c <= 0x218F) || (c >= 0x2C00 && c <= 0x2FEF)
         || (c >= 0x3001 && c <= 0xD7FF) || (c >= 0xF900 && c <= 0xFDCF)
         || (c >= 0xFDF0 && c <= 0xFFFD) || (c >= 0x10000 && c <= 0xEFFFF);
}

static int
tergi_name(unsigned c) {
  return tergi_nmstrt(c) || c == 0xB7 || (c >= 0x300 && c <= 0x36F)
         || (c >= 0x203F && c <= 0x2040);
}

static int
utf8_isName2(const ENCODING *enc, const char *p) {
  UNUSED_P(enc);
  return tergi_name(tergi_decode(p, 2));
}

static int
utf8_isName3(const ENCODING *enc, const char *p) {
  UNUSED_P(enc);
  return tergi_name(tergi_decode(p, 3));
}

static int
utf8_isName4(const ENCODING *enc, const char *p) {
  UNUSED_P(enc);
  return tergi_name(tergi_decode(p, 4));
}

static int
utf8_isNmstrt2(const ENCODING *enc, const char *p) {
  UNUSED_P(enc);
  return tergi_nmstrt(tergi_decode(p, 2));
}

static int
utf8_isNmstrt3(const ENCODING *enc, const char *p) {
  UNUSED_P(enc);
  return tergi_nmstrt(tergi_decode(p, 3));
}

static int
utf8_isNmstrt4(const ENCODING *enc, const char *p) {
  UNUSED_P(enc);
  return tergi_nmstrt(tergi_decode(p, 4));
}
"""

OLD_NAMES = r"""static int
utf8_isName2(const ENCODING *enc, const char *p) {
  UNUSED_P(enc);
  return UTF8_GET_NAMING2(namePages, (const unsigned char *)p);
}

static int
utf8_isName3(const ENCODING *enc, const char *p) {
  UNUSED_P(enc);
  return UTF8_GET_NAMING3(namePages, (const unsigned char *)p);
}

#define utf8_isName4 isNever

static int
utf8_isNmstrt2(const ENCODING *enc, const char *p) {
  UNUSED_P(enc);
  return UTF8_GET_NAMING2(nmstrtPages, (const unsigned char *)p);
}

static int
utf8_isNmstrt3(const ENCODING *enc, const char *p) {
  UNUSED_P(enc);
  return UTF8_GET_NAMING3(nmstrtPages, (const unsigned char *)p);
}

#define utf8_isNmstrt4 isNever
"""

patch("xmltok.c", [(OLD_NAMES, NAMES)])
print("patched", lib)
