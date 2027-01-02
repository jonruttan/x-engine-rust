//! Reading a FORM, with the library's reader macros in the loop.
//!
//! # Why this exists
//!
//! In the reference engine the reader IS the tokenizer: `x_token_analyse`
//! iterates the BASE'S TYPE-ALIST, and both the read-eval loop and `io read` go
//! through `x_token_read`. So a reader macro the library installs changes every
//! later read — `include` and the REPL included.
//!
//! # The order
//!
//! At every position where a form may begin, the registered analysers get first
//! refusal; the built-in syntax is the fallback. That ordering is what makes a
//! macro a macro — `'` must win over "symbol starting with a quote" — and it is
//! why the library installs its analysers ahead of the engine's own catch-all
//! rather than after it.
//!
//! The built-in syntax stays in Rust rather than being re-expressed as handlers
//! on the builtin types, which is where the reference puts it. Each of those
//! types carries a marker in its analyse slot instead, and a kind's syntax is
//! read only while its marker is there: a library that takes every analyser
//! off, as `Reader line` does to read prose, reads with its own alone.

use crate::diag::Cond;
use crate::engine::Engine;
use crate::obj::{Obj, NIL};
use crate::prims::tok::{analyse, handler, handler_list};
use crate::vocabulary::Family;

/// Which built-in syntax a base's reads fall back to, by the kind it makes.
/// Blanks and comments go with the last of them.
pub(crate) struct Syntax {
    list: bool,
    string: bool,
    character: bool,
    symbol: bool,
}

impl Syntax {
    pub(crate) fn any(&self) -> bool {
        self.list || self.string || self.character || self.symbol
    }
}

/// What the registered types made of a position.
enum Claim {
    /// A reader answered a token.
    Read(Obj),
    /// A type with no reader took the span and discarded it.
    Dropped,
    /// Nothing claimed it, or every reader declined.
    None,
}

impl Engine {
    /// One form from the engine's own reader, or `None` at end of input.
    /// One form from the CURRENT source — the innermost file being loaded, or
    /// the program's own input when nothing is loading.
    ///
    /// Which source that is matters, and not only for tidiness: x-lang's reader
    /// handlers call `(io read)` to read the rest of a literal they have begun,
    /// and while an `include` is running the thing being read is the FILE.
    pub fn read_form(&mut self) -> Result<Option<Obj>, Cond> {
        let b = self.current_buffer();
        if b.is_nil() {
            return Ok(None);
        }
        // Between forms the region is compacted, as the reference retains per
        // token: a file loads through a fixed region, and without this one
        // longer than the region reads past its end. Not inside a read, as a
        // handler's `(io read)` is: the outer reader holds offsets into the
        // region.
        if self.forms_reading == 0 {
            self.objects.buf_compact(b);
        }
        self.forms_reading += 1;
        let got = self.read_form_in(b);
        self.forms_reading -= 1;
        got
    }

    /// One byte from the current source.
    pub fn read_byte(&mut self) -> Option<u8> {
        let b = self.current_buffer();
        if b.is_nil() {
            return None;
        }
        self.objects.buf_next_byte(b)
    }

    /// The buffer being read: the head of the base's buffer row — the
    /// reference's `x_base_field_buffer(p_base)`.
    pub(crate) fn current_buffer(&self) -> Obj {
        let row = crate::base::get(&self.objects, self.base, crate::base::BUFFER);
        if row.is_nil() {
            return crate::obj::NIL;
        }
        self.objects.first(row)
    }

    /// The types registered on `base`, and the built-in syntax its reads may
    /// fall back to.
    ///
    /// A base with no catalogue is a tokenizer's: it has no built-in syntax,
    /// and a built-in type filed there by an allocation is no rule of its own.
    /// A full base has each kind's syntax while the kind's type carries the
    /// engine's marker in its analyse slot.
    pub(crate) fn reader_types(&self, base: Obj) -> (Vec<Obj>, Syntax) {
        let o = &self.objects;
        let full = !crate::base::catalogue_of(o, base).is_nil();
        let mut syntax = Syntax {
            list: full,
            string: full,
            character: full,
            symbol: full,
        };
        let mut types = Vec::new();
        let kind = |f| crate::objects::kind_index(f).map_or(NIL, |i| o.kind_handles[i]);
        let (list, string, character, symbol) = (
            kind(crate::objects::FLAG_PAIR),
            kind(crate::objects::FLAG_STR),
            kind(crate::objects::FLAG_CHAR),
            kind(crate::objects::FLAG_SYM),
        );
        for entry in o.list(crate::base::get(o, base, crate::base::TYPE_ALIST)) {
            let (handle, ty) = (o.first(entry), o.rest(entry));
            if !full && o.kind_handles.contains(&handle) {
                continue;
            }
            types.push(ty);
            if handle == list {
                syntax.list &= self.has_builtin_syntax(ty);
            } else if handle == string {
                syntax.string &= self.has_builtin_syntax(ty);
            } else if handle == character {
                syntax.character &= self.has_builtin_syntax(ty);
            } else if handle == symbol {
                syntax.symbol &= self.has_builtin_syntax(ty);
            }
        }
        (types, syntax)
    }

    /// Is the engine's marker among a type's analysers?
    fn has_builtin_syntax(&self, ty: Obj) -> bool {
        let marker = self.objects.builtin_syntax;
        let slot = self.objects.type_handler(ty, Family::Analyse);
        slot == marker
            || (self.objects.is_cell(slot) && self.objects.list(slot).any(|h| h == marker))
    }

    pub(crate) fn read_form_in(&mut self, b: Obj) -> Result<Option<Obj>, Cond> {
        loop {
            let (types, syntax) = self.reader_types(self.base);
            // Blanks and comments are built-in syntax too: with all of it off,
            // they are the registered types' to read.
            if syntax.any() {
                self.objects.buf_skip_blanks(b);
            }
            // The token starts here. A refill that has to make room keeps the
            // bytes from this mark on.
            let at = self.objects.buf_cursor(b);
            self.objects.set_buf_retain(b, at);
            let Some(c) = self.objects.buf_peek(b) else {
                return Ok(None);
            };
            // The form's source location, taken where it BEGINS — stamped on
            // whatever comes back, as the reference's `x_token_read` stamps
            // each token. Meta words exist only while the policy cell arms
            // them.
            let line = self.objects.buf_line(b);
            let file = self.objects.buf_file_id(b);
            let got = match self.try_macro(b, &types)? {
                Claim::Read(v) => v,
                Claim::Dropped => continue,
                Claim::None => match c {
                    b'(' if syntax.list => {
                        self.objects.buf_bump(b);
                        self.read_list_form(b)?
                    }
                    // A stray close paren is consumed, so a read loop makes
                    // progress, and answers nil.
                    b')' if syntax.list => {
                        self.objects.buf_bump(b);
                        NIL
                    }
                    b'"' if syntax.string => {
                        self.objects.buf_bump(b);
                        self.objects.buf_read_string(b)
                    }
                    b'#' if syntax.character
                        && self.objects.buf_byte_ahead(b, 1) == Some(b'\\') =>
                    {
                        self.objects.buf_bump(b);
                        self.objects.buf_bump(b);
                        self.objects.buf_read_char(b)
                    }
                    _ if syntax.symbol => self.read_atom_delimited(b)?,
                    // Nothing claims the byte: the end marker, as the
                    // reference answers.
                    _ => return Ok(None),
                },
            };
            self.objects.stamp_meta(got, line, file);
            // The buffer's live line advances past what the form consumed.
            self.objects.buf_line(b);
            return Ok(Some(got));
        }
    }

    /// An atom scan that honours registered DELIMIT handlers: after each
    /// accepted byte the handlers are offered the position, and a claim ends
    /// the token there — which is what makes `'a'b` two tokens. The handler
    /// is given a bounded view whose last char is the candidate.
    fn read_atom_delimited(&mut self, b: Obj) -> Result<Obj, Cond> {
        let base = self.base;
        let alist = crate::base::get(&self.objects, base, crate::base::TYPE_ALIST);
        let mut delims: Vec<Obj> = Vec::new();
        let types: Vec<Obj> = self
            .objects
            .list(alist)
            .map(|entry| self.objects.rest(entry))
            .collect();
        for t in types {
            let slot = handler(self, t, Family::Delimit);
            for h in handler_list(self, slot) {
                if !h.is_nil() {
                    delims.push(h);
                }
            }
        }
        if delims.is_empty() {
            return Ok(self.objects.buf_read_atom(b));
        }
        let text = self.objects.buf_text(b);
        let start = self.objects.buf_cursor(b);
        self.objects.set_buf_retain(b, start);
        let env = self.root_env();
        let mark = self.root_mark();
        for &h in &delims {
            self.root_push(h);
        }
        while let Some(c) = self.objects.buf_peek(b) {
            if c.is_ascii_whitespace() || c == b'(' || c == b')' || c == b';' {
                break;
            }
            let at = self.objects.buf_cursor(b);
            if at > self.objects.buf_retain(b) {
                // Offer the position: a view with the candidate as last char.
                // A view ends at the buffer's write mark, read here because
                // a peek may refill: past it a region holds stale bytes, and
                // a NUL scan per view walks the whole text per byte.
                let end = self.objects.buf_write(b);
                let view = self.objects.buf_to(text, at + 1, end);
                self.objects.set_buf_retain(view, at);
                let vmark = self.root_mark();
                self.root_push(view);
                let mut claimed = false;
                for &h in &delims {
                    let got = match self.call_with_values(h, &[view], env) {
                        Ok(v) => v,
                        Err(c) => {
                            self.root_truncate(mark);
                            return Err(c);
                        }
                    };
                    if !got.is_nil() {
                        claimed = true;
                        break;
                    }
                }
                self.root_truncate(vmark);
                if claimed {
                    break;
                }
            }
            self.objects.buf_bump(b);
        }
        self.root_truncate(mark);
        let end = self.objects.buf_cursor(b);
        let start = self.objects.buf_retain(b);
        Ok(self.objects.buf_atom_from(b, start, end))
    }

    /// A list, whose ELEMENTS are read as forms.
    ///
    /// That is the whole reason lists live here rather than in the lexer: every
    /// element is a position where a macro may begin, and `(def q 'str)` is the
    /// ordinary case. Reading elements with the bare lexer left macros working
    /// only at top level, which looks like working until the first quoted symbol
    /// inside a form.
    fn read_list_form(&mut self, b: Obj) -> Result<Obj, Cond> {
        // ROOTED AS THEY ARE READ. Elements accumulate in a Rust vector, and
        // reading a later one can run a READER MACRO — which is x-lang code,
        // which evaluates, which can collect. Everything read so far is then
        // reachable from nothing at all.
        //
        // This is the quiet one: it needs a macro inside a list, a collection
        // during it, and the list to be used afterwards. A boot does all three.
        let mark = self.root_mark();
        let mut items: Vec<Obj> = Vec::new();
        let mut tail = NIL;
        loop {
            self.objects.buf_skip_blanks(b);
            match self.objects.buf_peek(b) {
                // End of input INSIDE a list is truncation, and it raises —
                // the reference's list reader errors on the EOF sentinel
                // rather than answering a partial list.
                None => {
                    self.root_truncate(mark);
                    return Err(Cond::EngineMsg("Unterminated input".to_string()));
                }
                Some(b')') => {
                    self.objects.buf_bump(b);
                    break;
                }
                // A lone `.` marks the tail. It is only special standing alone:
                // `.5` and `foo.bar` are ordinary atoms. With no elements
                // before it, the list IS its tail: `( . x)` reads as the bare
                // form x.
                Some(b'.') if self.objects.buf_at_dot_separator(b) => {
                    self.objects.buf_bump(b);
                    if let Some(t) = self.read_form_in(b)? {
                        tail = t;
                        self.root_push(tail);
                    }
                    self.objects.buf_skip_blanks(b);
                    if self.objects.buf_peek(b) == Some(b')') {
                        self.objects.buf_bump(b);
                    }
                    break;
                }
                _ => match self.read_form_in(b)? {
                    Some(o) => {
                        self.root_push(o);
                        items.push(o);
                    }
                    // The input ended, or a registered type has taken the
                    // reader's place inside the list: neither closes it.
                    None => {
                        self.root_truncate(mark);
                        return Err(Cond::EngineMsg("Unterminated input".to_string()));
                    }
                },
            }
        }
        let mut out = tail;
        for &o in items.iter().rev() {
            out = self.objects.pair(o, out);
            self.root_push(out);
        }
        self.root_truncate(mark);
        Ok(out)
    }

    /// Give the registered analysers first refusal at this position.
    ///
    /// Every type is offered the position; the best score wins, and its
    /// readers run against the current buffer positioned on the span it
    /// claimed. A type with no analyse handler — which is most of them —
    /// costs one nil check.
    fn try_macro(&mut self, b: Obj, types: &[Obj]) -> Result<Claim, Cond> {
        // ROOTED for the same reason the scorer's locals are: the analysers and
        // readers below are x-lang code and may collect.
        let mark = self.root_mark();
        self.root_push(b);
        for t in types {
            self.root_push(*t);
        }
        let out = self.claim_and_read(b, types);
        self.root_truncate(mark);
        out
    }

    fn claim_and_read(&mut self, b: Obj, types: &[Obj]) -> Result<Claim, Cond> {
        // ONE CONTEST, then read with the winner. See `prims::tok::analyse`.
        // The contest runs on the buffer itself and takes a byte from the
        // source when it needs one, so nothing past the token is read but the
        // bytes an analyser looked at.
        let env = self.root_env();
        let Some((ty, claim, label)) = analyse(self, types, b, env)? else {
            return Ok(Claim::None);
        };
        // The magnitude is the span; the sign only ordered the contest.
        let n = claim.unsigned_abs();
        if n == 0 {
            return Ok(Claim::None);
        }
        // Read after the contest, whose refills may have moved the token to
        // the front of the region.
        let at = self.objects.buf_retain(b);
        // The reader runs on the CURRENT buffer, positioned on the claimed
        // span: retain at the start, cursor at the end, so `buf last-char` is
        // the final character the analyser accepted — and a handler that reads
        // FURTHER (`io read`, `tok read`) continues from the claim's end on
        // the same stream, as the reference's shared base buffer does.
        let reader = handler(self, ty, Family::Read);
        if reader.is_nil() {
            // A type with no read handler discards its span, as `x_token_read`
            // does: whitespace, comments.
            self.objects.set_buf_cursor(b, at + n);
            return Ok(Claim::Dropped);
        }
        // (buffer label): the label the winning state declared, or nil.
        let larg = crate::prims::tok::label_arg(self, label);
        self.root_push(larg);
        for rd in handler_list(self, reader) {
            if rd.is_nil() {
                continue;
            }
            self.objects.set_buf_retain(b, at);
            self.objects.set_buf_cursor(b, at + n);
            let bmark = self.root_mark();
            self.root_push(rd);
            let got = self.call_with_values(rd, &[b, larg], env)?;
            self.root_truncate(bmark);
            if !got.is_nil() {
                return Ok(Claim::Read(got));
            }
            // A declining handler backs off the claim for the next one.
            self.objects.set_buf_cursor(b, at);
        }
        self.objects.set_buf_retain(b, at);
        self.objects.set_buf_cursor(b, at);
        Ok(Claim::None)
    }

    /// Read one form from a BUFFER, leaving its cursor after what was read.
    ///
    /// This is `tok read`, and it is what a reader macro calls to read the form
    /// it prefixes: `%lit-read` answers `(lit X)` by reading X through here.
    pub fn read_form_at(&mut self, buf: Obj) -> Result<Obj, Cond> {
        self.forms_reading += 1;
        let form = self.read_form_in(buf);
        self.forms_reading -= 1;
        Ok(form?.unwrap_or(NIL))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objects::{FLAG_CHAR, FLAG_INT, FLAG_PAIR, FLAG_STR, FLAG_SYM};

    fn streamed(text: &str) -> Engine {
        let mut e = Engine::new();
        e.set_input_stream(Box::new(std::io::Cursor::new(text.as_bytes().to_vec())));
        e
    }

    fn unread(e: &Engine) -> u64 {
        let b = e.current_buffer();
        e.objects.buf_write(b) - e.objects.buf_cursor(b)
    }

    /// Nothing past the token is taken from the source but the byte that ended
    /// it, so what follows is there for whoever reads next.
    #[test]
    fn a_read_takes_no_more_than_the_token_needs() {
        let mut e = streamed("(1) rest 7 8\n");
        assert!(e.read_form().unwrap().is_some());
        assert_eq!(unread(&e), 0, "a list ends at its paren");
        assert!(e.read_form().unwrap().is_some());
        let n = e.read_form().unwrap().expect("7");
        assert_eq!(e.objects.as_int(n), 7);
        assert_eq!(unread(&e), 1, "a number ends at the blank after it");
    }

    /// `Reader line` takes every type's analysers off and reads with its own:
    /// with the markers gone the engine reads no syntax, blanks included.
    #[test]
    fn with_no_analyser_filed_nothing_is_read() {
        let mut e = streamed(" x ; y\n");
        for kind in [FLAG_SYM, FLAG_STR, FLAG_CHAR, FLAG_PAIR, FLAG_INT] {
            let base = e.base;
            let ty = e.objects.builtin_type_in(base, kind);
            e.objects.type_set_handler(ty, Family::Analyse, NIL);
        }
        assert!(e.read_form().unwrap().is_none());
        assert_eq!(e.read_byte(), Some(b' '), "the blank is still there");
    }

    /// One kind's marker off takes that kind's syntax off and no other's: a
    /// double quote is then a symbol's first character.
    #[test]
    fn a_kind_is_read_only_while_its_marker_is_filed() {
        let mut e = streamed("\"a\" (b)\n");
        let base = e.base;
        let ty = e.objects.builtin_type_in(base, FLAG_STR);
        e.objects.type_set_handler(ty, Family::Analyse, NIL);
        let a = e.read_form().unwrap().expect("a form");
        assert!(e.objects.is_sym(a));
        let b = e.read_form().unwrap().expect("a form");
        assert!(e.objects.is_pair(b));
    }

    /// A token longer than what is left of the region keeps its first bytes
    /// when the region makes room.
    #[test]
    fn a_token_that_crosses_the_regions_end_is_whole() {
        let mut e = streamed("(aaaaaaaaaa bbbbbbbbbb cccccccccc)\n");
        let region = e.objects.str_make(24);
        let b = e.objects.buf_writable(region, 0, 0);
        let row = e.objects.spair(b, NIL);
        crate::base::set(&mut e.objects, e.base, crate::base::BUFFER, row);
        let form = e.read_form().unwrap().expect("a form");
        let names: Vec<String> = e
            .objects
            .list(form)
            .map(|s| crate::diag::value_text(&e.objects, s))
            .collect();
        assert_eq!(names, ["aaaaaaaaaa", "bbbbbbbbbb", "cccccccccc"]);
    }

    /// A token base reads a descriptor through rows of its own: a type with no
    /// reader drops its span, and the end is the end marker. The engine's own
    /// syntax is not there to read what no rule claims.
    #[test]
    fn a_token_base_reads_a_descriptor_with_its_own_rules() {
        use std::os::unix::io::AsRawFd;
        let p = std::env::temp_dir().join(format!("xrs-tokbase-{}.x", std::process::id()));
        std::fs::write(&p, "a a ab a").unwrap();
        let file = std::fs::File::open(&p).unwrap();
        let off = crate::objects::META_LEN * 8;
        let src = format!(
            r#"(def %setw (%coord (lit ptr) (lit set-word!)))
               (def %o2p (%coord (lit obj) (lit ->ptr)))
               (def %one (fn (_ n) (fn (_ b s c)
                 (match ((= c n) (%seq (%setw (%o2p s) {off} 1) s)) (#t ())))))
               (def tb ((%coord (lit base) (lit make-tok))))
               (def %mt (%coord (lit base) (lit make-type)))
               (%mt tb "A" (pair (pair (lit analyse) (%one 97))
                                 (pair (pair (lit read) (fn (_ . args) 7)) ())))
               (%mt tb "BLANK" (pair (pair (lit analyse) (%one 32)) ()))
               (def %next (pair (%coord (lit io) (lit read)) ()))
               tb"#
        );
        let (mut e, tb) = crate::testkit::eval_ok(&src);
        let own = e
            .objects
            .first(crate::base::get(&e.objects, tb, crate::base::FILEIN));
        e.objects
            .set_data(own, 0, crate::obj::Word::from_i64(file.as_raw_fd() as i64));
        let beval = "((%coord (lit base) (lit eval)) tb %next)";
        for _ in 0..3 {
            let v = e.eval_str(beval).expect("a token");
            assert_eq!(e.objects.as_int(v), 7);
        }
        let end = e.eval_str(beval).expect("the end marker");
        let _ = std::fs::remove_file(&p);
        assert!(end == e.token_eof, "no rule claims the b");
    }
}
