//! The process I/O boundary.
//!
//! Writing needs only the object model — stdout is a process resource, not part
//! of the engine — so `write-str` sits at the objects level. READING is different:
//! it consumes the same stream the program arrived on, so it needs the engine.
//! The two signatures say so.
//!
//! The reading instructions work on the SAME stream the program arrived on. The engine
//! owns its reader for that reason: what `read-char` should answer is whatever is
//! left after the form being evaluated, which a reader living in `main` could not
//! be asked, and an engine reading real stdin would find already consumed.

use crate::diag::Cond;
use crate::engine::Engine;
use crate::eval::EvalResult;
use crate::obj::EnvId;
use crate::obj::{Obj, NIL};
use crate::objects::Objects;
use crate::prim::PrimDef;
use std::io::Write;

/// The OUT port: raw bytes of a string to the current output, and NIL rather
/// than a count. Nothing in x-lang's library reads the return, which is exactly
/// why it is easy to get wrong in either direction and why the conformance case
/// asserts the side effect and the answer in one breath.
/// The engine's own render handler, installed on every base's builtin types.
///
/// The reference's per-kind registration gives each base's int/str/symbol/list
/// types a C write handler the library's boot pushes then shadow; a child base
/// never boots a library, so this is the handler its stacks carry. Renders
/// with the same text the engine's diagnostics use.
pub(crate) fn engine_render(a_: &mut Objects, a: &[Obj]) -> Result<Obj, Cond> {
    let text = crate::diag::value_text(a_, a[0]);
    let out = std::io::stdout();
    let mut h = out.lock();
    let _ = h.write_all(text.as_bytes());
    let _ = h.flush();
    Ok(a[0])
}

/// Not part of the instruction set: in the prim table so types can hold a
/// callable, never bound and never filed in the catalogue.
#[rustfmt::skip]
pub(crate) const ENGINE_RENDER: PrimDef =
    PrimDef::row(Some("%engine-render"), None, 1, engine_render_u);

/// The fd the library has routed output to: the second cell of the base's
/// files row, which `Stream with-file` and `%stderr` swap.
fn out_fd(a_: &Objects, base: Obj) -> i64 {
    let files = crate::base::get(a_, base, crate::base::FILES);
    if files.is_nil() {
        return 1;
    }
    let cell = a_.first(a_.rest(files));
    if cell.is_nil() {
        return 1;
    }
    // The slot holds an INT object — the boot fills 0/1/2 and
    // `%set-output-fd!` stores `File open`'s answer with set-first!. A raw
    // word (library code writing through %set-cell-int!) is taken as the
    // descriptor itself; the object test is strict enough that a small fd
    // can never read as one.
    let w = a_.data(cell, 0);
    let o = w.as_obj();
    if w.raw() >= 8 && w.raw() % 8 == 0 && a_.is(o, crate::objects::FLAG_INT) {
        a_.as_int(o)
    } else {
        w.raw() as i64
    }
}

fn write_str(e: &mut Engine, base: Obj, a: &[Obj]) -> EvalResult {
    let text = e.objects.str_val(a[0]);
    let fd = out_fd(&e.objects, base);
    if fd == 1 {
        let out = std::io::stdout();
        let mut h = out.lock();
        let _ = h.write_all(text.as_bytes());
        let _ = h.flush();
    } else {
        x_engine_foreign::write_fd(fd as i32, text.as_bytes());
    }
    Ok(NIL)
}

/// One byte from the input stream; nil at end of input. A NUL byte read from the
/// stream is a char like any other, so exhaustion and a zero byte stay distinct.
fn read_char(e: &mut Engine, _base: Obj, _a: &[Obj]) -> EvalResult {
    match e.read_byte() {
        Some(b) => Ok(e.objects.char_new(b as u32)),
        None => Ok(NIL),
    }
}

/// `(io read)` — one FORM, unevaluated. `%token-eof` at end of input.
///
/// A top-level `()` reads as nil, so end of input is a value of its own: a
/// loop that stopped at nil would stop at the first `()` in its input. A caller
/// that wants nil at the end reads through x-lang's `(Io read)`.
fn read_form(e: &mut Engine, _base: Obj, _a: &[Obj]) -> EvalResult {
    Ok(e.read_form()?.unwrap_or(e.token_eof))
}

/// `(io repl-read)` — the same read, as the REPL calls it.
///
/// A REPL needs three outcomes: a value (nil included), a clean end of input,
/// and a truncated form, which arrives as a raise.
fn repl_read(e: &mut Engine, _base: Obj, _a: &[Obj]) -> EvalResult {
    Ok(e.read_form()?.unwrap_or(e.token_eof))
}

/// `(include "path")` — read a file and evaluate its forms AT TOP LEVEL.
///
/// The caller's environment is deliberately NOT used, and this is the contract
/// rather than a shortcut. Every form in a loaded file is a top-level form, so:
///
/// * its `def`s must bind GLOBALLY. x-lang's own loader wraps `include` in a
///   `fn` (lib/x/boot/module.x makes the bare `include` relative-aware), so the
///   caller's env is that wrapper's activation frame — and a file's definitions
///   would land there and vanish when it returned. The symptom is not an error:
///   the include succeeds and the names are simply Unbound afterwards.
/// * a CLOSURE the file defines must not capture the includer's frames. The
///   reference engine records what that costs — a closure captures the env head,
///   so the loader wrapper's own formals (`path`, `name`) would shadow the
///   global env inside every loaded function forever.
///
/// The path resolves against the working directory, which is the convention
/// x-lang's harnesses rely on: they chdir to the engine root so a prelude can
/// include the engine's own committed base paths.
fn include(e: &mut Engine, args: Obj, env: EnvId) -> EvalResult {
    let form = e.nth(args, 0);
    // The PATH is evaluated in the caller's env — it is an ordinary argument,
    // and a caller computing one from a local is entitled to.
    let p = e.eval(form, env)?;
    let path = e.objects.str_val(p);
    // The file stays OPEN while its fd rides the filein row, as the
    // reference's include keeps its fd until the pop.
    let mut file = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(_) => return Err(Cond::CannotInclude(path)),
    };
    let mut src = String::new();
    {
        use std::io::Read;
        if file.read_to_string(&mut src).is_err() {
            return Err(Cond::CannotInclude(path));
        }
    }
    #[cfg(unix)]
    let fd = {
        use std::os::unix::io::AsRawFd;
        file.as_raw_fd() as i64
    };
    #[cfg(not(unix))]
    let fd = -1;
    e.files.push(file);
    // Register (id . path) in the persistent file registry and stamp the
    // file's buffer with the id — a form's file id rides its meta and is
    // read when an error fires, possibly long after this include pops.
    let file_id = {
        let base = e.base;
        // The row's VALUE is the (id . path) alist itself; ids grow
        // monotonically and the head entry carries the highest.
        let alist = crate::base::get(&e.objects, base, crate::base::FILE_REGISTRY);
        let id = if alist.is_nil() {
            1
        } else {
            let head = e.objects.first(alist);
            e.objects.data(e.objects.first(head), 0).raw() as i64 + 1
        };
        let idc = e.objects.spair(NIL, NIL);
        e.objects.set_data(idc, 0, crate::obj::Word(id as u64));
        let entry = e.objects.spair(idc, p);
        let cell = e.objects.spair(entry, alist);
        crate::base::set(&mut e.objects, base, crate::base::FILE_REGISTRY, cell);
        id
    };
    let top = e.root_env();
    // HIDE what is pending, so every form in the file sees tail position exactly
    // as it would at the true top level. The reference does the same thing to
    // its save stack and says why: each form read from a file IS a top-level
    // form, and its `def`s must bind globally rather than as locals of whatever
    // was being evaluated when the load was triggered.
    //
    // Without this an included file's definitions land in the includer's frame
    // and vanish with it — and since x-lang's own loader wraps `include` in a
    // `fn`, that is every file the library loads.
    let outer = e.hide_pending();
    // The hidden list is reachable from nothing while the load runs.
    let mark = e.root_mark();
    e.root_push(outer);
    let r = e.eval_source_file(&src, top, fd, file_id);
    e.restore_pending(outer);
    e.root_truncate(mark);
    e.files.pop();
    r
}

crate::uniform_value!(engine_render_u, engine_render, 1);
crate::uniform_op!(include_u, include);
crate::uniform_engine!(write_str_u, write_str, 1);
crate::uniform_engine!(read_char_u, read_char, 0);
crate::uniform_engine!(read_form_u, read_form, 0);
crate::uniform_engine!(repl_read_u, repl_read, 0);

#[rustfmt::skip]
pub const TABLE: &[PrimDef] = &[
    PrimDef::row(Some("include"), None, 0, include_u),
    PrimDef::row(None, Some(("io", "write-str")), 1, write_str_u),
    PrimDef::row(None, Some(("io", "read-char")), 0, read_char_u),
    PrimDef::row(None, Some(("io", "read")), 0, read_form_u),
    PrimDef::row(None, Some(("io", "repl-read")), 0, repl_read_u),
];

#[cfg(test)]
mod tests {
    use crate::engine::Engine;
    use crate::obj::NIL;
    use crate::testkit::{raises, truthy, CATALOGUE};

    /// NIL, not a byte count. Both halves of the contract in one assertion, the
    /// way x-lang states it.
    #[test]
    fn write_str_answers_nil() {
        assert!(truthy(r#"(eq? ((%coord (lit io) (lit write-str)) "") ())"#));
    }

    /// A non-string operand is READ, not refused: its data word is taken as an
    /// address and the bytes there are written. Nonsense output, no raise —
    /// which is what a machine does with a bad address that happens to be mapped.
    #[test]
    fn a_non_string_operand_is_read_not_refused() {
        assert!(!raises("((%coord (lit io) (lit write-str)) 5)"));
    }

    /// Reading past the end answers nil rather than blocking or panicking. The
    /// test stream is whatever `eval_str` was handed, which is already exhausted
    /// by the time the last form runs.
    #[test]
    fn read_char_at_end_of_input_is_nil() {
        assert!(truthy("(eq? ((%coord (lit io) (lit read-char))) ())"));
    }

    /// THREE outcomes, not two. The whole reason the sentinel exists.
    ///
    /// Driven through the engine API rather than the source string, because the
    /// stream `io read` consumes is the ENGINE'S — the program text — and not
    /// the source a test happens to be evaluating.
    #[test]
    fn repl_read_tells_the_value_nil_apart_from_the_end_of_input() {
        let mut e = Engine::new();
        e.set_input("()");
        let read = e
            .eval_str(&format!("{}\n(%coord (lit io) (lit repl-read))", CATALOGUE))
            .expect("repl-read");

        // `()` reads as nil and is a VALUE. It must not look like an ending.
        let env = e.root_env();
        let first = e.call_with_values(read, &[], env).expect("first read");
        assert!(first.is_nil(), "() reads as nil");
        assert!(
            !e.objects.is_token_eof(first),
            "the value nil must not be the sentinel"
        );

        // Now the input really is exhausted.
        let second = e.call_with_values(read, &[], env).expect("second read");
        assert!(
            e.objects.is_token_eof(second),
            "end of input must answer %token-eof"
        );
    }

    /// And `read` answers it too, as x-engine-c#57 makes it: a loop that
    /// stopped at nil would stop at the first `()` in its input.
    #[test]
    fn read_answers_the_sentinel_at_end_of_input() {
        let mut e = Engine::new();
        e.set_input("");
        let read = e
            .eval_str(&format!("{}\n(%coord (lit io) (lit read))", CATALOGUE))
            .expect("read");
        let env = e.root_env();
        let v = e.call_with_values(read, &[], env).expect("read at eof");
        assert!(e.objects.is_token_eof(v), "read answers the sentinel");
    }

    /// Compared by IDENTITY, so it must not be `eq?`-confusable with a number
    /// or with nil — the conflation lib/x/repl/loop.x warns about.
    #[test]
    fn the_sentinel_is_not_confusable_with_nil_or_a_number() {
        assert!(truthy("(match ((eq? %token-eof ()) ()) (#t 1))"));
        assert!(truthy("(match ((eq? %token-eof 0) ()) (#t 1))"));
        assert!(truthy("(same? %token-eof %token-eof)"));
    }

    /// A raise inside an included file, caught by a guard in a closure body
    /// around the include: the guard's handler answers, and the file's
    /// trailing forms stay unread.
    #[test]
    fn a_raise_in_an_include_inside_a_closure_is_caught() {
        let p = std::env::temp_dir().join(format!("xrs-incl-{}.x", std::process::id()));
        std::fs::write(&p, "(def zz-a 1)\n(error \"boom\")\n(def zz-b 2)\n").unwrap();
        let src = format!("((fn (_) (guard (e 7) (include \"{}\"))))", p.display());
        let got = crate::testkit::int_of(&src);
        let _ = std::fs::remove_file(&p);
        assert_eq!(got, 7);
    }

    /// A file read through a region smaller than itself, as x-lang's loader
    /// reads one through a 64 KB string: every form arrives, and the bytes
    /// after the region are untouched.
    #[test]
    fn a_file_longer_than_its_region_reads_inside_it() {
        use std::os::unix::io::AsRawFd;
        let p = std::env::temp_dir().join(format!("xrs-region-{}.x", std::process::id()));
        let text: String = (0..40).map(|i| format!("(def zz-{} {})\n", i, i)).collect();
        std::fs::write(&p, &text).unwrap();
        let file = std::fs::File::open(&p).unwrap();
        let mut e = Engine::new();
        let region = e.objects.str_make(64);
        let after = e.objects.str_make(64);
        let before = e.objects.bytes_of(after);
        let b = e.objects.buf_writable(region, 0, 0);
        let bcell = e.objects.spair(b, NIL);
        crate::base::set(&mut e.objects, e.base, crate::base::BUFFER, bcell);
        let fd = e.objects.int(file.as_raw_fd() as i64);
        let fcell = e.objects.spair(fd, NIL);
        crate::base::set(&mut e.objects, e.base, crate::base::FILEIN, fcell);
        let mut n = 0;
        while let Some(form) = e.read_form().expect("read") {
            assert!(e.objects.is_pair(form), "form {} is a list", n);
            n += 1;
        }
        let _ = std::fs::remove_file(&p);
        assert_eq!(n, 40);
        assert_eq!(e.objects.bytes_of(after), before);
    }
}
