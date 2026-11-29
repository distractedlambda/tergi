/* Hooks that the patched llex.c and lparser.c call, so that compare.c
   learns where tokens and escapes are, and how the parser reads `global`
   and attributes. instrument adds the calls, and compare.c defines the
   functions. */

#ifndef lexcheck_h
#define lexcheck_h

struct LexState;

/* At the top of the loop in llex, which runs once for each space, line
   break and comment before a token, and once for the token. */
void lexcheck_mark(struct LexState *ls);
/* After llex has read a token. */
void lexcheck_token(struct LexState *ls, int token);
/* At the backslash of an escape in a short string. */
void lexcheck_esc(struct LexState *ls);
/* Each time read_string checks for the closing quote, which it does
   right after each escape. */
void lexcheck_str(struct LexState *ls);
/* At the start of luaX_next, which makes the next token current. */
void lexcheck_next(struct LexState *ls);
/* In getvarattribute, just before it checks for the `<` of an
   attribute. */
void lexcheck_attrib(struct LexState *ls);
/* At the start of globalstatfunc, where the current token is the
   `global` of a declaration. */
void lexcheck_global(struct LexState *ls);

#endif
