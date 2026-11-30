#!/usr/bin/env python3
r"""Patches GNU make 4.4.1 so that it reports how it reads a makefile.

With TERGI_MAKE_LOG set to a path, the patched make reads the makefile,
writes a log there and stops before it builds anything. It also stops
doing what would make the log depend on anything but the makefile:

- Every reference expands to as many bytes as it has, so that offsets
  in expanded text are offsets in the source. A call of eval, info,
  warning or error expands to spaces, since those always expand to
  nothing, and other references to `x`s. `$$` stays `$$`. No function
  runs, so neither the shell nor eval does.
- Make reads every branch of a conditional, as tergi does, rather than
  skipping the ones it doesn't take.
- include and load read nothing.
- A line of a rule without a colon, which make calls a missing
  separator, is read as if it had expanded to nothing, since it could
  have with other values.

The log has one event on each line. Buffers that make reads are written
in hex, so that the check can find where each of their bytes came from,
and positions are offsets into them:

  RAW <hex>        a logical line, as readline returns it
  RECIPE           that line is a line of the current rule's recipe
  RECIPE_IGN       ... of a rule without targets, which make ignores
  COL <hex>        the line after collapse_continuations and
                   remove_comments
  ASSIGN <def>     a variable assignment, whose definition starts at
                   <def> in COL; the words before it are modifiers
  VAR <name> <len> <after>
                   the name of the variable and where its operator ends
  DEFINE <p> <name> <after> <len>
                   define, with its name at <p>; with an operator, the
                   name starts at <name> and has <len> bytes, and the
                   operator ends at <after>, which are -1 otherwise
  DLINE <hex>      a line of a define's body after collapse_continuations
  DNEST <p>        ... that is another define, which starts at <p>
  DENDEF <p>       ... that is an endef, at <p>, after remove_comments
  DBODY <hex>      the whole body
  UNDEFINE <p>     undefine, with its name at <p>
  BLANK            a line with nothing on it but a comment
  COND <s> <e>     a conditional's word, in COL
  CONDQ <open> <s1> <e1> <mid> <s2> <e2> <close>
                   the strings that ifeq and ifneq compare
  DIRECTIVE <s> <e>
                   export, unexport, vpath, include or load
  RULE             a rule's line
  CUT <c> <p>      where its first `;` or `#` is, if any (c is `-` if
                   not), in RAW2
  RAW2 <hex>       the line after find_map_unquote
  RL <hex>         the line without the cut part, after
                   collapse_continuations
  EOL / NOTARGETS / EMPTY / NOSEP / NOFILES
                   a rule's line that has no words, has no targets,
                   expands to nothing, has no colon, or whose targets
                   expand to nothing
  TWORD <s> <len>  a word that make expands while it looks for the colon
  SEMI1 <off>      a `;` in the last word, <off> bytes after its start,
                   which cuts the line; it was a `\;` as in SEMI2
  COLON <p> <len>  the colon, `::`, `&:` or `&::`
  TARGETVAR <def>  a target-specific variable whose definition starts at
                   <def> in RL; VAR follows, in RL
  TV <hex>         its value
  PREREQS          the prerequisites follow
  RL2 <hex>        RL after find_char_unquote takes the backslashes out of
                   `\=` in the prerequisites
  SEMI2 <off>      a `;` in the expanded prerequisites, which starts the
                   recipe, <off> bytes after their start; it was a `\;`
                   that find_map_unquote took the backslash out of
  STATIC <off>     the colon of a static pattern rule, <off> bytes after
                   the start of the prerequisites
  ONESHELL <n>     whether .ONESHELL is a target, at the end
  CMDS <hex>       the recipe of a rule, as make keeps it
  RCP <hex>        a line of that recipe as make expands it, after the
                   collapse of continuations in references in new_job
  EXP <buf> <p> <len>
                   make expands <len> bytes at <p> in the buffer <buf>,
                   which is col, rl, def, tv or rcp
  D <p>            ... with `$$` at <p>
  R <p> <e> <s> <e2> <colon> <eq>
                   ... with a reference from <p> to <e>, whose name is
                   from <s> to <e2>; a substitution reference has the
                   places of its `:` and `=`, which are -1 otherwise, or
                   -2 when make finds them in an expanded name
  F <p> <s> <e2> <e>
                   ... with a call from <p> to <e>, whose name is from
                   <s> to <e2>
  A <s> <e>        ... an argument of the last call
  END              the end of the expansion

Usage: instrument.py <make source directory>
"""

import pathlib
import sys

src = pathlib.Path(sys.argv[1]) / "src"


def patch(name, old, new, count=1):
    path = src / name
    text = path.read_text()
    found = text.count(old)
    if found != count:
        sys.exit(f"{name}: expected {count} of {old!r}, found {found}")
    path.write_text(text.replace(old, new))


# The logging functions, at the end of read.c.
LOG = r"""

/* tergi: the log that dev/reference/make reads.  */

#include <stdarg.h>

static FILE *tk_out;
int tk_fake;
int tk_exp_on;
const char *tk_col;
static const char *tk_ctx_start;
long tk_next_base = -1;
struct tk_frame { const char *save; long base; };
#define TK_STACK 100000
static struct tk_frame tk_stack[TK_STACK];
static int tk_sp;
static char **tk_cmds;
static size_t tk_ncmds;

void
tk_init (void)
{
  const char *f = getenv ("TERGI_MAKE_LOG");
  if (f)
    tk_out = fopen (f, "w");
}

int
tk_active (void)
{
  return tk_out != 0;
}

void
tk_printf (const char *fmt, ...)
{
  va_list ap;
  if (!tk_out)
    return;
  va_start (ap, fmt);
  vfprintf (tk_out, fmt, ap);
  va_end (ap);
}

void
tk_hex (const char *tag, const char *s, size_t n)
{
  size_t i;
  if (!tk_out)
    return;
  fprintf (tk_out, "%s ", tag);
  for (i = 0; i < n; i++)
    fprintf (tk_out, "%02x", (unsigned char) s[i]);
  fputc ('\n', tk_out);
}

long
tk_enter (const char *string, const char *save)
{
  long base = -1;
  if (tk_next_base >= 0)
    base = tk_next_base;
  else if (tk_sp == 0 && tk_exp_on && tk_ctx_start)
    base = string - tk_ctx_start;
  tk_next_base = -1;
  if (tk_sp < TK_STACK)
    {
      tk_stack[tk_sp].save = save;
      tk_stack[tk_sp].base = base;
    }
  tk_sp++;
  return base;
}

void
tk_leave (void)
{
  tk_sp--;
}

long
tk_off (const char *p)
{
  struct tk_frame *f;
  if (!tk_exp_on || tk_sp == 0 || tk_sp > TK_STACK)
    return -1;
  f = &tk_stack[tk_sp - 1];
  if (f->base < 0)
    return -1;
  return f->base + (p - f->save);
}

void
tk_expand (const char *name, const char *start, const char *s, size_t len)
{
  char *save_buf;
  size_t save_len;
  if (!tk_out)
    return;
  fprintf (tk_out, "EXP %s %ld %lu\n", name, (long) (s - start),
           (unsigned long) len);
  if (len > 0)
    {
      install_variable_buffer (&save_buf, &save_len);
      tk_exp_on = 1;
      tk_ctx_start = start;
      variable_expand_string (NULL, s, len);
      tk_exp_on = 0;
      tk_ctx_start = 0;
      restore_variable_buffer (save_buf, save_len);
    }
  fprintf (tk_out, "END\n");
}

void
tk_save_cmds (const char *commands, size_t n)
{
  if (!tk_out || n == 0)
    return;
  tk_cmds = xrealloc (tk_cmds, (tk_ncmds + 1) * sizeof (char *));
  tk_cmds[tk_ncmds++] = xstrndup (commands, n);
}

/* What new_job does to a line before it expands it.  */
static void
tk_collapse_refs (char *line)
{
  char *in, *out, *ref;
  in = out = line;
  while ((ref = strchr (in, '$')) != 0)
    {
      ++ref;
      if (out != in)
        memmove (out, in, ref - in);
      out += ref - in;
      in = ref;
      if (*ref == '(' || *ref == '{')
        {
          char openparen = *ref;
          char closeparen = openparen == '(' ? ')' : '}';
          char *outref;
          int count;
          char *p;
          *out++ = *in++;
          outref = out;
          count = 0;
          while (*in != '\0')
            {
              if (*in == closeparen && --count < 0)
                break;
              else if (*in == '\\' && in[1] == '\n')
                {
                  int quoted = 0;
                  for (p = in - 1; p > ref && *p == '\\'; --p)
                    quoted = !quoted;
                  if (quoted)
                    *out++ = *in++;
                  else
                    {
                      in += 2;
                      NEXT_TOKEN (in);
                      while (out > outref && ISBLANK (out[-1]))
                        --out;
                      *out++ = ' ';
                    }
                }
              else
                {
                  if (*in == openparen)
                    ++count;
                  *out++ = *in++;
                }
            }
        }
    }
  if (out != in)
    memmove (out, in, strlen (in) + 1);
}

static void
tk_recipe_line (char *line)
{
  tk_collapse_refs (line);
  tk_hex ("RCP", line, strlen (line));
  tk_expand ("rcp", line, line, strlen (line));
}

/* Report each recipe as chop_commands splits it, and stop.  */
void
tk_finish (void)
{
  size_t i;
  int oneshell = one_shell;
  tk_printf ("ONESHELL %d\n", oneshell);
  for (i = 0; i < tk_ncmds; i++)
    {
      char *c = tk_cmds[i];
      size_t l = strlen (c);
      tk_hex ("CMDS", c, l);
      if (oneshell)
        {
          if (l > 0 && c[l - 1] == '\n')
            c[l - 1] = '\0';
          tk_recipe_line (c);
        }
      else
        {
          char *p = c;
          while (*p != '\0')
            {
              char *end = p;
              char *line;
            find_end:;
              end = strchr (end, '\n');
              if (end == NULL)
                end = p + strlen (p);
              else if (end > p && end[-1] == '\\')
                {
                  int backslash = 1;
                  if (end > p + 1)
                    {
                      const char *b;
                      for (b = end - 2; b >= p && *b == '\\'; --b)
                        backslash = !backslash;
                    }
                  if (backslash)
                    {
                      ++end;
                      goto find_end;
                    }
                }
              line = xstrndup (p, end - p);
              tk_recipe_line (line);
              free (line);
              p = end;
              if (*p != '\0')
                ++p;
            }
        }
    }
  fclose (tk_out);
  tk_out = 0;
}
"""

(src / "read.c").write_text((src / "read.c").read_text() + LOG)

patch(
    "makeint.h",
    "#define ISBLANK(c)",
    """void tk_init (void);
int tk_active (void);
void tk_printf (const char *fmt, ...);
void tk_hex (const char *tag, const char *s, size_t n);
long tk_enter (const char *string, const char *save);
void tk_leave (void);
long tk_off (const char *p);
void tk_expand (const char *name, const char *start, const char *s, size_t len);
void tk_save_cmds (const char *commands, size_t n);
void tk_finish (void);
extern int tk_fake;
extern int tk_exp_on;
extern const char *tk_col;
extern long tk_next_base;
#define ISBLANK(c)""",
)

# main: open the log first, and stop once the makefiles are read.
patch(
    "main.c",
    "    read_files = read_all_makefiles (makefiles == 0 ? 0 : makefiles->list);",
    """    tk_fake = tk_active ();
    read_files = read_all_makefiles (makefiles == 0 ? 0 : makefiles->list);
    if (tk_active ())
      {
        tk_finish ();
        exit (0);
      }""",
)
patch(
    "main.c",
    "  initialize_stopchar_map();",
    "  initialize_stopchar_map();\n  tk_init ();",
)

# Assignments to MAKEFLAGS read the options again, and would read the
# expanded value.
patch(
    "main.c",
    """reset_makeflags (enum variable_origin origin)
{
""",
    """reset_makeflags (enum variable_origin origin)
{
  if (tk_fake)
    return;
""",
)

# ---------------------------------------------------------------------
# Expansion: report references, and expand each to as many bytes, while
# make reads the makefile.

patch(
    "expand.c",
    """  save = length == SIZE_MAX ? xstrdup (string) : xstrndup (string, length);
  p = save;
""",
    """  save = length == SIZE_MAX ? xstrdup (string) : xstrndup (string, length);
  p = save;
  tk_enter (string, save);
""",
)
patch(
    "expand.c",
    """  free (save);

  variable_buffer_output (o, "", 1);
  return (variable_buffer + line_offset);""",
    """  free (save);
  tk_leave ();

  variable_buffer_output (o, "", 1);
  return (variable_buffer + line_offset);""",
)
patch(
    "expand.c",
    """        case '$':
        case '\\0':
          /* $$ or $ at the end of the string means output one $ to the
             variable output buffer.  */
          o = variable_buffer_output (o, p1, 1);
          break;""",
    """        case '$':
        case '\\0':
          /* $$ or $ at the end of the string means output one $ to the
             variable output buffer.  */
          if (tk_fake && *p == '$')
            {
              if (tk_off (p1) >= 0)
                tk_printf ("D %ld\\n", tk_off (p1));
              o = variable_buffer_output (o, "$$", 2);
            }
          else
            o = variable_buffer_output (o, p1, 1);
          break;""",
)
patch(
    "expand.c",
    """            char openparen = *p;
            char closeparen = (openparen == '(') ? ')' : '}';
            const char *begp;
            const char *beg = p + 1;""",
    """            char openparen = *p;
            char closeparen = (openparen == '(') ? ')' : '}';
            const char *begp;
            const char *beg = p + 1;
            const char *tk_d = p - 1;
            const char *tk_name_end = 0;
            long tk_colon = -1, tk_eq = -1;""",
)
patch(
    "expand.c",
    """                if (count < 0)
                  {
                    abeg = expand_argument (beg, p); /* Expand the name.  */""",
    """                if (count < 0)
                  {
                    tk_name_end = p;
                    tk_next_base = tk_off (beg);
                    abeg = expand_argument (beg, p); /* Expand the name.  */
                    tk_next_base = -1;""",
)
patch(
    "expand.c",
    """                const char *subst_beg = colon + 1;
                const char *subst_end = lindex (subst_beg, end, '=');""",
    """                const char *subst_beg = colon + 1;
                const char *subst_end = lindex (subst_beg, end, '=');
                if (subst_end != 0)
                  {
                    tk_colon = abeg ? -2 : tk_off (colon);
                    tk_eq = abeg ? -2 : tk_off (subst_end);
                  }""",
)
patch(
    "expand.c",
    "                    if (v != 0 && *v->value != '\\0')",
    "                    if (!tk_fake && v != 0 && *v->value != '\\0')",
)
patch(
    "expand.c",
    "                o = reference_variable (o, beg, end - beg);\n",
    "                {\n                  if (!tk_fake)\n                    o = reference_variable (o, beg, end - beg);\n                }\n",
)
patch(
    "expand.c",
    """            free (abeg);
          }
          break;""",
    """            {
              const char *tk_e = *p ? p + 1 : p;
              const char *tk_ne = tk_name_end ? tk_name_end
                                  : abeg ? strchr (tk_d + 2, closeparen) : end;
              size_t tk_n = tk_e - tk_d;
              if (tk_off (tk_d) >= 0)
                tk_printf ("R %ld %ld %ld %ld %ld %ld\\n", tk_off (tk_d),
                           tk_off (tk_e), tk_off (tk_d + 2), tk_off (tk_ne),
                           tk_colon, tk_eq);
              while (tk_fake && tk_n-- > 0)
                o = variable_buffer_output (o, "x", 1);
            }
            free (abeg);
          }
          break;""",
)
patch(
    "expand.c",
    "          o = reference_variable (o, p, 1);\n",
    """          if (tk_off (p - 1) >= 0)
            tk_printf ("R %ld %ld %ld %ld -1 -1\\n", tk_off (p - 1),
                       tk_off (p + 1), tk_off (p), tk_off (p + 1));
          if (tk_fake)
            o = variable_buffer_output (o, "xx", 2);
          else
            o = reference_variable (o, p, 1);
""",
)

# Functions: expand every argument, but run nothing.
patch(
    "function.c",
    """  beg = *stringp + 1;

  entry_p = lookup_function (beg);

  if (!entry_p)
    return 0;
""",
    """  const char *tk_d = *stringp - 1;
  beg = *stringp + 1;

  entry_p = lookup_function (beg);

  if (!entry_p)
    return 0;
""",
)
patch(
    "function.c",
    """  *stringp = end;

  /* Get some memory to store the arg pointers.  */""",
    """  *stringp = end;
  if (tk_off (tk_d) >= 0)
    tk_printf ("F %ld %ld %ld %ld\\n", tk_off (tk_d), tk_off (tk_d + 2),
               tk_off (tk_d + 2 + entry_p->len), tk_off (end + 1));

  /* Get some memory to store the arg pointers.  */""",
)
patch("function.c", "  if (entry_p->expand_args)\n", "  if (tk_fake || entry_p->expand_args)\n", count=2)
patch(
    "function.c",
    "          *argvp = expand_argument (p, next);\n",
    """          if (tk_off (p) >= 0)
            tk_printf ("A %ld %ld\\n", tk_off (p), tk_off (next));
          tk_next_base = tk_off (p);
          *argvp = expand_argument (p, next);
          tk_next_base = -1;
""",
)
patch(
    "function.c",
    "  *op = expand_builtin_function (*op, nargs, argv, entry_p);\n",
    """  if (!tk_fake)
    *op = expand_builtin_function (*op, nargs, argv, entry_p);
  else
  {
    size_t tk_n = end + 1 - tk_d;
    const char *fill = (streq (entry_p->name, "eval")
                        || streq (entry_p->name, "info")
                        || streq (entry_p->name, "warning")
                        || streq (entry_p->name, "error")) ? " " : "x";
    while (tk_n-- > 0)
      *op = variable_buffer_output (*op, fill, 1);
  }
""",
)

# != runs no shell.
patch(
    "variable.c",
    "        alloc_value = shell_result (q);\n",
    "        alloc_value = tk_fake ? xstrdup (\"\") : shell_result (q);\n",
)

# ---------------------------------------------------------------------
# Reading the makefile.

patch(
    "read.c",
    """      /* If this line is empty, skip it.  */
      if (line[0] == '\\0')
        continue;

      linelen = strlen (line);""",
    """      tk_hex ("RAW", line, strlen (line));

      /* If this line is empty, skip it.  */
      if (line[0] == '\\0')
        continue;

      linelen = strlen (line);""",
)
patch(
    "read.c",
    """          if (no_targets)
            /* Ignore the commands in a rule with no targets.  */
            continue;""",
    """          if (no_targets)
            {
              /* Ignore the commands in a rule with no targets.  */
              tk_printf ("RECIPE_IGN\\n");
              continue;
            }""",
)
patch(
    "read.c",
    """              memcpy (&commands[commands_idx], line + 1, linelen - 1);
              commands_idx += linelen - 1;
              commands[commands_idx++] = '\\n';
              continue;""",
    """              memcpy (&commands[commands_idx], line + 1, linelen - 1);
              commands_idx += linelen - 1;
              commands[commands_idx++] = '\\n';
              tk_printf ("RECIPE\\n");
              continue;""",
)
patch(
    "read.c",
    """      collapse_continuations (collapsed);
      remove_comments (collapsed);
""",
    """      collapse_continuations (collapsed);
      remove_comments (collapsed);
      tk_hex ("COL", collapsed, strlen (collapsed));
      tk_col = collapsed;
""",
)
patch(
    "read.c",
    """          /* Variable assignment ends the previous rule.  */
          record_waiting_files ();
""",
    """          /* Variable assignment ends the previous rule.  */
          record_waiting_files ();

          if (tk_active () && vmod.undefine_v)
            {
              tk_printf ("UNDEFINE %ld\\n", (long) (p - collapsed));
              tk_expand ("col", collapsed, p, strlen (p));
            }
          else if (tk_active () && vmod.define_v)
            {
              struct variable tv;
              const char *r = parse_variable_definition (p, &tv);
              tk_printf ("DEFINE %ld %ld %ld %ld\\n", (long) (p - collapsed),
                         r ? (long) (tv.name - collapsed) : -1L,
                         r ? (long) (r - collapsed) : -1L,
                         r ? (long) tv.length : -1L);
              if (r)
                {
                  tk_expand ("col", collapsed, p, tv.name + tv.length - p);
                  tk_expand ("col", collapsed, r, strlen (r));
                }
              else
                tk_expand ("col", collapsed, p, strlen (p));
            }
          else if (tk_active ())
            {
              struct variable tv;
              const char *r = parse_variable_definition (p, &tv);
              tk_printf ("ASSIGN %ld\\n", (long) (p - collapsed));
              tk_printf ("VAR %ld %ld %ld\\n", (long) (tv.name - collapsed),
                         (long) tv.length, (long) (r - collapsed));
              tk_expand ("col", collapsed, tv.name, tv.length);
              tk_expand ("col", collapsed, tv.value, strlen (tv.value));
            }
""",
)
patch(
    "read.c",
    """      /* If this line is completely empty, ignore it.  */
      if (*p == '\\0')
        continue;""",
    """      /* If this line is completely empty, ignore it.  */
      if (*p == '\\0')
        {
          tk_printf ("BLANK\\n");
          continue;
        }""",
)
for word, cond in [
    ("export", 'word1eq ("export") || word1eq ("unexport")'),
    ("vpath", 'word1eq ("vpath")'),
]:
    patch(
        "read.c",
        f"      if ({cond})\n        {{\n",
        f"""      if ({cond})
        {{
          tk_printf ("DIRECTIVE %ld %ld\\n", (long) (p - collapsed), (long) (p - collapsed + wlen));
          tk_expand ("col", collapsed, p2, strlen (p2));
""",
    )
patch(
    "read.c",
    """          /* Include ends the previous rule.  */
          record_waiting_files ();
""",
    """          /* Include ends the previous rule.  */
          record_waiting_files ();
          tk_printf ("DIRECTIVE %ld %ld\\n", (long) (p - collapsed), (long) (p - collapsed + wlen));
          tk_expand ("col", collapsed, p2, strlen (p2));
          if (tk_active ())
            continue;
""",
)
patch(
    "read.c",
    """          /* Load ends the previous rule.  */
          record_waiting_files ();
""",
    """          /* Load ends the previous rule.  */
          record_waiting_files ();
          tk_printf ("DIRECTIVE %ld %ld\\n", (long) (p - collapsed), (long) (p - collapsed + wlen));
          tk_expand ("col", collapsed, p2, strlen (p2));
          if (tk_active ())
            continue;
""",
)

# Rules.
patch(
    "read.c",
    """        enum make_word_type wtype;
        char *cmdleft, *semip = 0, *lb_next;
        size_t plen = 0;
        char *colonp;
        const char *end, *beg; /* Helpers for whitespace stripping. */
""",
    """        enum make_word_type wtype;
        char *cmdleft, *semip = 0, *lb_next;
        size_t plen = 0;
        char *colonp;
        const char *end, *beg; /* Helpers for whitespace stripping. */
        const char *tk_ws = 0, *tk_piece = 0;
        long tk_after = 0;
""",
)
patch(
    "read.c",
    """        cmdleft = find_map_unquote (line, MAP_SEMI|MAP_COMMENT|MAP_VARIABLE);
""",
    """        cmdleft = find_map_unquote (line, MAP_SEMI|MAP_COMMENT|MAP_VARIABLE);
        tk_printf ("RULE\\n");
        tk_printf ("CUT %c %ld\\n", cmdleft ? *cmdleft : '-',
                   cmdleft ? (long) (cmdleft - line) : -1L);
        tk_hex ("RAW2", line, strlen (line));
""",
)
patch(
    "read.c",
    """        collapse_continuations (line);

        /* We can't expand the entire line, since if it's a per-target""",
    """        collapse_continuations (line);
        tk_hex ("RL", line, strlen (line));

        /* We can't expand the entire line, since if it's a per-target""",
)
patch(
    "read.c",
    """          case w_eol:
            if (cmdleft != 0)
              O (fatal, fstart, _("missing rule before recipe"));""",
    """          case w_eol:
            tk_printf ("EOL\\n");
            if (cmdleft != 0)
              O (fatal, fstart, _("missing rule before recipe"));""",
)
patch(
    "read.c",
    """            /* We accept and ignore rules without targets for
               compatibility with SunOS 4 make.  */
            no_targets = 1;
            continue;

          default:""",
    """            /* We accept and ignore rules without targets for
               compatibility with SunOS 4 make.  */
            tk_printf ("NOTARGETS\\n");
            no_targets = 1;
            continue;

          default:""",
)
patch(
    "read.c",
    """        p2 = variable_expand_string (NULL, lb_next, wlen);

        while (1)
          {
            lb_next += wlen;""",
    """        tk_printf ("TWORD %ld %ld\\n", (long) (lb_next - line), (long) wlen);
        tk_expand ("rl", line, lb_next, wlen);
        p2 = variable_expand_string (NULL, lb_next, wlen);
        tk_piece = p2;

        while (1)
          {
            tk_ws = lb_next;
            lb_next += wlen;""",
)
patch(
    "read.c",
    """            if (colonp)
              {
                /* If the previous character is '&', back up before '&:' */
                if (colonp > p2 && colonp[-1] == '&')
                  --colonp;

                break;
              }""",
    """            if (colonp)
              {
                /* If the previous character is '&', back up before '&:' */
                if (colonp > p2 && colonp[-1] == '&')
                  --colonp;

                {
                  long at = (long) (tk_ws - line) + (colonp - tk_piece);
                  int n = 1 + (*colonp == '&');
                  if (colonp[n] == ':')
                    n++;
                  tk_printf ("COLON %ld %d\\n", at, n);
                  tk_after = at + n;
                }
                break;
              }""",
)
patch(
    "read.c",
    """            p2 += strlen (p2);
            *(p2++) = ' ';
            p2 = variable_expand_string (p2, lb_next, wlen);""",
    """            p2 += strlen (p2);
            *(p2++) = ' ';
            tk_printf ("TWORD %ld %ld\\n", (long) (lb_next - line), (long) wlen);
            tk_expand ("rl", line, lb_next, wlen);
            p2 = variable_expand_string (p2, lb_next, wlen);
            tk_piece = p2;""",
)
patch(
    "read.c",
    """            /* Ignore an empty line.  */
            if (*p2 == '\\0')
              continue;
""",
    """            /* Ignore an empty line.  */
            if (*p2 == '\\0')
              {
                tk_printf ("EMPTY\\n");
                continue;
              }
            if (tk_active ())
              {
                tk_printf ("NOSEP\\n");
                continue;
              }
""",
)
patch(
    "read.c",
    """        p2 = parse_var_assignment (p2, 1, &vmod);
        if (vmod.assign_v)
          {""",
    """        {
          const char *tk_p2 = p2;
          p2 = parse_var_assignment (p2, 1, &vmod);
          if (vmod.assign_v)
            tk_printf ("TARGETVAR %ld\\n", (long) (tk_after + (p2 - tk_p2)));
          if (vmod.assign_v && tk_active ())
            {
              struct variable tv;
              const char *r = parse_variable_definition (p2, &tv);
              long at = tk_after + (tv.name - tk_p2);
              tk_printf ("VAR %ld %ld %ld\\n", at, (long) tv.length,
                         (long) (tk_after + (r - tk_p2)));
              tk_expand ("rl", line, line + at, tv.length);
            }
        }
        if (vmod.assign_v)
          {""",
)
patch(
    "read.c",
    """            record_target_var (filenames, p2,
                               vmod.override_v ? o_override : o_file,
                               &vmod, fstart);""",
    """            if (tk_active ())
              {
                struct variable tv;
                parse_variable_definition (p2, &tv);
                tk_hex ("TV", tv.value, strlen (tv.value));
                tk_expand ("tv", tv.value, tv.value, strlen (tv.value));
              }
            record_target_var (filenames, p2,
                               vmod.override_v ? o_override : o_file,
                               &vmod, fstart);""",
)
patch(
    "read.c",
    """        /* Expand the dependencies, etc.  */
        if (*lb_next != '\\0')
          {""",
    """        tk_printf ("PREREQS\\n");
        tk_hex ("RL2", line, strlen (line));
        tk_expand ("rl", line, lb_next, strlen (lb_next));
        /* Expand the dependencies, etc.  */
        if (*lb_next != '\\0')
          {""",
)
patch(
    "read.c",
    """        if (p != 0)
          {
            struct nameseq *target;""",
    """        if (p != 0)
          tk_printf ("STATIC %ld\\n", (long) (p - p2));
        if (p != 0)
          {
            struct nameseq *target;""",
)
patch(
    "read.c",
    """  const char *implicit_percent;
  const char *name;

  /* If we've already snapped deps,""",
    """  const char *implicit_percent;
  const char *name;

  if (commands_idx > 0)
    tk_save_cmds (commands, commands_idx);

  /* If we've already snapped deps,""",
)

patch(
    "read.c",
    """        if (!filenames)
          {
            /* We accept and ignore rules without targets for
               compatibility with SunOS 4 make.  */
            no_targets = 1;
            continue;
          }""",
    """        if (!filenames)
          {
            /* We accept and ignore rules without targets for
               compatibility with SunOS 4 make.  */
            tk_printf ("NOFILES\\n");
            no_targets = 1;
            continue;
          }""",
)

patch(
    "read.c",
    """            /* Look for a semicolon in the expanded line.  */
            if (cmdleft == 0)
              {
                cmdleft = find_char_unquote (p2, ';');
                if (cmdleft != 0)
                  *(cmdleft++) = '\\0';
              }""",
    """            /* Look for a semicolon in the expanded line.  */
            if (cmdleft == 0)
              {
                cmdleft = find_char_unquote (p2, ';');
                if (cmdleft != 0)
                  tk_printf ("SEMI2 %ld\\n", (long) (cmdleft - p2));
                if (cmdleft != 0)
                  *(cmdleft++) = '\\0';
              }""",
)

patch(
    "read.c",
    """                if (cmdleft != 0)
                  {
                    size_t p2_off = p2 - variable_buffer;""",
    """                if (cmdleft != 0)
                  {
                    size_t p2_off = p2 - variable_buffer;
                    tk_printf ("SEMI1 %ld\\n", (long) (cmdleft - p2));""",
)

# define.
patch(
    "read.c",
    """      collapse_continuations (line);

      /* If the line doesn't begin with a tab, test to see if it introduces
         another define, or ends one.  Stop if we find an 'endef' */
      if (line[0] != cmd_prefix)
        {
          p = next_token (line);
          len = strlen (p);

          /* If this is another 'define', increment the level count.  */
          if ((len == 6 || (len > 6 && ISBLANK (p[6])))
              && strneq (p, "define", 6))
            ++nlevels;
""",
    """      tk_hex ("RAW", line, strlen (line));
      collapse_continuations (line);

      /* If the line doesn't begin with a tab, test to see if it introduces
         another define, or ends one.  Stop if we find an 'endef' */
      if (line[0] != cmd_prefix)
        {
          p = next_token (line);
          len = strlen (p);

          /* If this is another 'define', increment the level count.  */
          if ((len == 6 || (len > 6 && ISBLANK (p[6])))
              && strneq (p, "define", 6))
            {
              ++nlevels;
              tk_printf ("DNEST %ld\\n", (long) (p - line));
            }
""",
)
patch(
    "read.c",
    """              p += 5;
              remove_comments (p);""",
    """              tk_printf ("DENDEF %ld\\n", (long) (p - line));
              p += 5;
              remove_comments (p);""",
)
patch(
    "read.c",
    """      /* Add this line to the variable definition.  */
      len = strlen (line);""",
    """      /* Add this line to the variable definition.  */
      tk_hex ("DLINE", line, strlen (line));
      len = strlen (line);""",
)
patch(
    "read.c",
    """              if (--nlevels == 0)
                break;""",
    """              if (--nlevels == 0)
                {
                  tk_hex ("DLINE", line, strlen (line));
                  break;
                }""",
)
patch(
    "read.c",
    """  /* We've got what we need; define the variable.  */
  if (idx == 0)
    definition[0] = '\\0';
  else
    definition[idx - 1] = '\\0';
""",
    """  /* We've got what we need; define the variable.  */
  if (idx == 0)
    definition[0] = '\\0';
  else
    definition[idx - 1] = '\\0';
  tk_hex ("DBODY", definition, strlen (definition));
  tk_expand ("def", definition, definition, strlen (definition));
""",
)

# Conditionals: read every branch, and report where things are.
patch(
    "read.c",
    """  /* Found one: skip past it and any whitespace after it.  */
  line += len;
  NEXT_TOKEN (line);
""",
    """  tk_printf ("COND %ld %ld\\n", (long) (line - tk_col), (long) (line - tk_col + len));

  /* Found one: skip past it and any whitespace after it.  */
  line += len;
  NEXT_TOKEN (line);
""",
)
patch(
    "read.c",
    """  for (i = 0; i < o; ++i)
    if (conditionals->ignoring[i])""",
    """  for (i = 0; i < o; ++i)
    if (!tk_fake && conditionals->ignoring[i])""",
)
patch(
    "read.c",
    """      /* Expand the thing we're looking up, so we can use indirect and
         constructed variable names.  */
      var = allocated_variable_expand (line);""",
    """      /* Expand the thing we're looking up, so we can use indirect and
         constructed variable names.  */
      tk_expand ("col", tk_col, line, strlen (line));
      var = allocated_variable_expand (line);""",
)
patch(
    "read.c",
    """      char *s1, *s2;
      size_t l;
      char termin = *line == '(' ? ',' : *line;
""",
    """      char *s1, *s2;
      size_t l;
      char termin = *line == '(' ? ',' : *line;
      long tk_open = line - tk_col, tk_s1, tk_e1, tk_mid, tk_s2;
""",
)
patch(
    "read.c",
    """      if (termin == ',')
        {
          /* Strip blanks after the first string.  */
          char *p = line++;
          while (ISBLANK (p[-1]))
            --p;
          *p = '\\0';
        }
      else
        *line++ = '\\0';

      s2 = variable_expand (s1);""",
    """      tk_s1 = s1 - tk_col;
      tk_mid = line - tk_col;
      if (termin == ',')
        {
          /* Strip blanks after the first string.  */
          char *p = line++;
          while (ISBLANK (p[-1]))
            --p;
          *p = '\\0';
          tk_e1 = p - tk_col;
        }
      else
        {
          tk_e1 = line - tk_col;
          *line++ = '\\0';
        }

      tk_expand ("col", tk_col, s1, strlen (s1));
      s2 = variable_expand (s1);""",
)
patch(
    "read.c",
    """      if (*line == '\\0')
        return -1;

      *(line++) = '\\0';
      NEXT_TOKEN (line);
      if (*line != '\\0')
        EXTRATEXT ();

      s2 = variable_expand (s2);""",
    """      if (*line == '\\0')
        return -1;

      tk_s2 = s2 - tk_col;
      tk_printf ("CONDQ %ld %ld %ld %ld %ld %ld %ld\\n", tk_open, tk_s1, tk_e1,
                 tk_mid, tk_s2, (long) (line - tk_col), (long) (line - tk_col));
      *(line++) = '\\0';
      tk_expand ("col", tk_col, s2, strlen (s2));
      NEXT_TOKEN (line);
      if (*line != '\\0')
        EXTRATEXT ();

      s2 = variable_expand (s2);""",
)
patch(
    "read.c",
    """ DONE:
  /* Search through the stack to see if we're ignoring.  */
  for (i = 0; i < conditionals->if_cmds; ++i)
    if (conditionals->ignoring[i])
      return 1;
  return 0;""",
    """ DONE:
  if (tk_fake)
    return 0;
  /* Search through the stack to see if we're ignoring.  */
  for (i = 0; i < conditionals->if_cmds; ++i)
    if (conditionals->ignoring[i])
      return 1;
  return 0;""",
)
