//! The base: the execution context, reachable by reflection.
//!
//! `p_base` IS the execution context — that is x-lang's model, not a detail of
//! the C engine. A base carries the interpreter's state as a PAIR TYPE, and the
//! library reaches into it by walking the routes the engine commits to in
//! `tools/contract/base-paths.x`.
//!
//! # The layout
//!
//! A flat spine, one cell per route, so that a route ends at the CELL whose
//! `first` is its value — the convention `base-paths.x` documents and the
//! conformance prelude relies on:
//!
//! ```text
//!   (env base f f)            the environment pair, (env . env-root)
//!   (type-alist base r)       registered types, by name
//!   (error-str base r r)      the last error's text
//!   (err-line base r r r)
//!   (err-file base r r r r)
//!   (file-registry base r r r r r)
//!   (obj-meta-extra base r r r r r r)
//!   (prims base r r r r r r r) the primitive catalogue
//! ```
//!
//! The STEPS are this engine's to choose — decision L1 exists so that a
//! different object model can arrange its base differently. The NAMES are not:
//! the library resolves them by name at runtime.
//!
//! Flat, rather than the C's nested fields, because there is nothing here to
//! nest yet. It grows a layout when it grows contents.

use crate::obj::{EnvId, Obj, NIL};
use crate::objects::Objects;

/// One cell per committed route, in the order `base-paths.x` declares.
///
/// The order is the contract. Adding a route means appending here AND to
/// base-paths.x, and the two are checked against each other by
/// [`tests::every_declared_route_resolves`].
pub const ROUTES: &[&str] = &[
    // The environment pair, where x-engine-c keeps it: see `env_pair`.
    "env",
    "type-alist",
    "error-str",
    "err-line",
    "err-file",
    "file-registry",
    "obj-meta-extra",
    "prims",
    // --- the heap's registration lists, and the allocation ceiling ---
    // These are LISTS the engine prepends to, not collector internals.
    // x-lang's own note is explicit: a registered callable is "intended to be
    // invoked once per garbage-collection mark phase BY THE CONSUMING LAYER".
    // The engine records; the library invokes.
    "heap-mark-hooks",
    "heap-free-hooks",
    "heap-mark-roots",
    "alloc-limit",
    "alloc-count",
    // --- routes the LIBRARY walks, rooted at the base ---
    // Each is a cell the library reads or writes by name. They are here rather
    // than folded into the engine's own state because the library resolves them
    // at runtime and would die on the first one missing.
    "line",
    "files",
    "profile",
    "false",
    // The REPL's two: the fd currently being read, and the buffer being read
    // from. lib/x/repl/loop.x snapshots the fd per read so a cancelled read can
    // un-poison it, and resets the buffer when a form is abandoned.
    "filein",
    "buffer",
    // --- the evaluator's own state, as the reference keeps it ---
    // The save stack decides what a `def` is; the tco pair is the deferred
    // tail; sigint is the interrupt flag object %sigint-flag also names; the
    // error-handler cell holds the active guard chain.
    crate::vocabulary::ROUTE_SAVE_STACK,
    crate::vocabulary::ROUTE_TCO_EXPR,
    crate::vocabulary::ROUTE_TCO_ENV,
    crate::vocabulary::ROUTE_SIGINT,
    crate::vocabulary::ROUTE_ERROR_HANDLER,
    // The true SINGLETON, walked by name as `false` is.
    crate::vocabulary::ROUTE_TRUE,
    // The raised-error value: one ERR, (code . subject), filled per raise.
    crate::vocabulary::ROUTE_ERR,
    // The ROOT CHAIN's field cell, as x-engine-c's heap-root-chain: its first
    // word is the head of a chain of off-heap cells that compiled frames
    // link in (lib/x/tool/asm-compile.x, the function world). The collector
    // marks what each holds.
    "heap-root-chain",
];

/// Slots the heap instructions reach for by name.
pub const OBJ_META_EXTRA: usize = 6;
pub const ERR_LINE: usize = 3;
pub const ERR_FILE: usize = 4;
pub const FILE_REGISTRY: usize = 5;

/// The raw int inside a slot's cell — nil-safe on both hops.
pub fn cell_int(o: &Objects, base: Obj, n: usize) -> i64 {
    let c = slot(o, base, n);
    if c.is_nil() {
        return 0;
    }
    o.data(c, 0).raw() as i64
}

pub fn set_cell_int(o: &mut Objects, base: Obj, n: usize, v: i64) {
    let c = slot(o, base, n);
    if c.is_nil() {
        return;
    }
    o.set_data(c, 0, crate::obj::Word(v as u64));
}
pub const TYPE_ALIST: usize = 1;
pub const ERROR_STR: usize = 2;
pub const MARK_HOOKS: usize = 8;
pub const FREE_HOOKS: usize = 9;
pub const MARK_ROOTS: usize = 10;
pub const ALLOC_LIMIT: usize = 11;
pub const ALLOC_COUNT: usize = 12;
pub const LINE: usize = 13;
pub const FILES: usize = 14;
pub const PROFILE: usize = 15;
pub const FALSE: usize = 16;
pub const FILEIN: usize = 17;
pub const BUFFER: usize = 18;
pub const SAVE_STACK: usize = 19;
pub const TCO_EXPR: usize = 20;
pub const TCO_ENV: usize = 21;
pub const SIGINT: usize = 22;
pub const ERROR_HANDLER: usize = 23;
pub const TRUE: usize = 24;
pub const ERR: usize = 25;
pub const HEAP_ROOT_CHAIN: usize = 26;

/// The `env` route, the reference's current-env field; a top-level form
/// evaluates in `env_of`, the root slot.
const ENV_SLOT: usize = 0;
const PRIMS_SLOT: usize = 7;

/// Build a base spine with every route present and nil-valued, then fill the
/// two the engine sets itself.
///
/// Every cell EXISTS even when its value is nil: a route that resolved to
/// nothing would be indistinguishable from a route the engine forgot, and the
/// library's walk would answer nil rather than failing.
/// A spine of `n` holders, each holding a fresh one-word cell the library can
/// read with `%cell-int` and write with `%set-cell-int!` — the reference's
/// profile spine, whose element i is a holder over counter i's atom:
/// lib/x/tool/profile.x reads it as `(%cell-int (first (first (rest^i
/// spine))))`.
fn holder_spine(o: &mut Objects, n: usize) -> Obj {
    let mut spine = NIL;
    for _ in 0..n {
        let cell = raw_cell(o, 0);
        let holder = o.spair(cell, NIL);
        spine = o.spair(holder, spine);
    }
    spine
}

/// A spine of cells, with SPAIR cells the collector traverses — for rows
/// whose cells hold object references (the files row's fd INT objects).
fn obj_cell_spine(o: &mut Objects, n: usize) -> Obj {
    let mut spine = NIL;
    for _ in 0..n {
        let cell = o.spair(NIL, NIL);
        spine = o.spair(cell, spine);
    }
    spine
}

/// A cell whose first data word IS the number, not a pointer to one.
///
/// `%cell-int` in lib/x/boot/data.x is a RAW WORD READ —
/// `(%ptr-ref-word (%obj->ptr x) %data-off-0)` — so a cell holding an int
/// OBJECT answers that object's ADDRESS. A fresh base's line counter came back
/// as 27021584 instead of 1, and every fd read the same way.
///
/// The library WRITES these too, with `%set-cell-int!`, so the slot has to be a
/// place a bare integer lives rather than a reference to one.
fn raw_cell(o: &mut Objects, n: i64) -> Obj {
    // A RAW kind, not a spair: the collector marks it and never traverses
    // it. Its value word GROWS (line numbers, counters), and a spair cell
    // here had the mark phase treating every 8-aligned value as an object
    // reference — writing mark bits into arbitrary heap words.
    let cell = o.alloc(crate::objects::FLAG_BUFMARKS, 2);
    o.set_data(cell, 0, crate::obj::Word(n as u64));
    cell
}

pub fn build(o: &mut Objects, catalogue: Obj, env: EnvId) -> Obj {
    let base = shell(o);
    fill(o, base, catalogue, env);
    base
}

/// A base with its routes and nothing on them: untyped spairs and the label,
/// so it can be the stamping base for its own contents (`fill`).
pub fn shell(o: &mut Objects) -> Obj {
    let mut spine = NIL;
    for _ in 0..ROUTES.len() {
        spine = o.spair(NIL, spine);
    }
    // The base's own label: a NON-navigable atom whose bytes are "BASE" — the
    // reference's x_eval_obj sentinel. `type name` answers its bytes, and the
    // printer renders the base as the bounded opaque form instead of walking
    // the whole spine.
    let label = o.base_label();
    let base = o.spair(spine, NIL);
    o.set_type_word(base, label);
    base
}

/// Put a shell's contents on its routes. Every typed object is stamped from
/// the running base, so a child is filled with the child running.
pub fn fill(o: &mut Objects, base: Obj, catalogue: Obj, env: EnvId) {
    // The base is two units, as the reference's is: the spine first, the slot
    // vector second (`crate::slots`). The label rides the base object.
    let slots = crate::slots::make(o);
    o.set_data(base, 1, slots.word());
    // The error-scratch atom: every engine-raised condition writes its
    // message into this base's atom and raises THE ATOM — one identity the
    // printer knows (#54). Its bytes are this base's error-str row.
    let scratch = o.error_atom();
    set_slot(o, base, ERROR_STR, scratch);
    // `(env . env-root)`, one step inside the slot: the running environment and
    // the one top-level forms evaluate in. x-lang repoints the root with
    // set-rest!, as it does the reference's.
    let env_obj = o.env_obj(env);
    set_slot(o, base, PRIMS_SLOT, catalogue);
    let envs = o.spair(env_obj, env_obj);
    let field = o.spair(envs, NIL);
    set_slot(o, base, ENV_SLOT, field);

    // The library's own slots, laid out the way it reads them.
    // A fresh base's line counter reads 1: the first line of the source is
    // line one, and x-lang's own spec says so. The row is a STACK, one counter
    // per input source, as x-engine-c keeps it: a pushed source conses its own
    // counter on and the pop takes it off. x-lang reads `(first row)`.
    let line = line_push(o, NIL);
    set_slot(o, base, LINE, line);
    // The extended-meta policy cell: how many meta words an allocation
    // prepends. Zero until the boot arms it.
    let mc = raw_cell(o, 0);
    set_slot(o, base, OBJ_META_EXTRA, mc);
    // The allocation ceiling (0, unarmed) and the count of objects this base
    // holds, which the allocator and the sweep keep (`count_allocs`).
    let limit = raw_cell(o, 0);
    set_slot(o, base, ALLOC_LIMIT, limit);
    let count = raw_cell(o, 0);
    set_slot(o, base, ALLOC_COUNT, count);
    // The raise-site snapshot cells (io error-line / error-file read them).
    let el = raw_cell(o, 0);
    set_slot(o, base, ERR_LINE, el);
    let ef = raw_cell(o, 0);
    set_slot(o, base, ERR_FILE, ef);
    // stdin, stdout, stderr: the library indexes the second and third, and
    // the engine's own write path reads the second, so the cells carry the
    // real descriptors from birth.
    let files = obj_cell_spine(o, 3);
    let mut at = files;
    for fd in 0..3i64 {
        let c = o.first(at);
        let v = o.int(fd);
        o.set_data(c, 0, v.word());
        at = o.rest(at);
    }
    set_slot(o, base, FILES, files);
    // The root chain's field cell. A RAW cell: its word is a machine-stack
    // address the tracer must never follow as an object; the mark phase
    // walks the chain itself (`Engine::mark_phase`). 0 is the empty chain.
    let chain = raw_cell(o, 0);
    set_slot(o, base, HEAP_ROOT_CHAIN, chain);
    // Counters: eleven, as x-engine-c's profile spine holds them
    // (include/x-eval-layout.h) -- allocs, evals, tco, assoc calls and
    // steps, sym-find calls and steps, gc runs, bst hits and misses, env
    // steps. Ones this engine does not count stay zero.
    let profile = holder_spine(o, 11);
    set_slot(o, base, PROFILE, profile);
    // A HOLDER CELL per singleton, as the reference's eval fields are: the
    // route lands on the holder, whose FIRST is the singleton — what the
    // predicates and the base-paths spec read — and whose REST is scratch
    // x-lang writes (module.x hangs the include list there).
    // The parked tail's two CELLS, as the reference's tco_expr and tco_env
    // fields are: the route lands on the cell, whose first is the form (or
    // its environment). Compiled code parks a tail call by writing that
    // word, and fn-compile's apply routine reads it there.
    let te = o.spair(NIL, NIL);
    set_slot(o, base, TCO_EXPR, te);
    let tv = o.spair(NIL, NIL);
    set_slot(o, base, TCO_ENV, tv);
    let f = o.false_obj();
    let fh = o.spair(f, NIL);
    set_slot(o, base, FALSE, fh);
    let t = o.true_obj();
    let th = o.spair(t, NIL);
    set_slot(o, base, TRUE, th);
    // A cell holding the fd, so `(%cell-int (first …))` reads it. 0 is stdin,
    // which is where a bare engine's program arrives.
    let fd = raw_cell(o, 0);
    set_slot(o, base, FILEIN, fd);
    // The buffer slot exists and is empty: the library resets what it finds
    // here, and a route that walked off the end would answer nil either way —
    // indistinguishable from a route this engine forgot.
    set_slot(o, base, BUFFER, NIL);
}

/// The cell at `n` steps of `rest` from the base.
fn cell(o: &Objects, base: Obj, n: usize) -> Obj {
    // The spine is the base's first unit.
    let mut at = o.first(base);
    for _ in 0..n {
        at = o.rest(at);
    }
    at
}

fn set_slot(o: &mut Objects, base: Obj, n: usize, v: Obj) {
    let c = cell(o, base, n);
    o.set_data(c, 0, v.word());
}

pub(crate) fn slot(o: &Objects, base: Obj, n: usize) -> Obj {
    o.first(cell(o, base, n))
}

/// The base's environment pair, `(env . env-root)`: the first of the first
/// slot. x-engine-c keeps its pair at the same place, and a language may read
/// it there by address from compiled code.
pub fn env_pair(o: &Objects, base: Obj) -> Obj {
    o.first(slot(o, base, ENV_SLOT))
}

/// The environment a top-level form evaluates in: the base's root slot.
///
/// The rest of the environment pair, as the reference's env-root is the rest
/// half of its env pair. The engine reads it afresh for every top-level form,
/// as `x_toplevel_enter` sets env from env-root, so x-lang moving the root
/// slot (`%module-program!` gives a program its own environment under the
/// platform's) moves where `include`, `eval!` and the program's forms bind.
pub fn env_of(o: &Objects, base: Obj) -> EnvId {
    o.env_id(o.rest(env_pair(o, base)))
}

pub fn catalogue_of(o: &Objects, base: Obj) -> Obj {
    slot(o, base, PRIMS_SLOT)
}

/// The LINE row with a fresh counter at 1 pushed on `stack`: a pushed input
/// source counts its own lines from one.
pub fn line_push(o: &mut Objects, stack: Obj) -> Obj {
    let counter = raw_cell(o, 1);
    o.spair(counter, stack)
}

/// The current source's line: the top counter of the LINE stack.
pub fn line(o: &Objects, base: Obj) -> i64 {
    let stack = slot(o, base, LINE);
    if stack.is_nil() {
        return 0;
    }
    let counter = o.first(stack);
    if counter.is_nil() {
        return 0;
    }
    o.data(counter, 0).raw() as i64
}

/// Indices into `Objects::state_nodes`.
pub const SN_SAVE: usize = 0;
pub const SN_TCO_EXPR: usize = 1;
pub const SN_TCO_ENV: usize = 2;
pub const SN_HANDLER: usize = 3;

/// Resolve the evaluator-state nodes for a base, for `Objects::state_nodes`.
/// The tco rows resolve to the cell each holds: the parked word is its first.
pub fn state_nodes(o: &Objects, base: Obj) -> [Obj; 4] {
    [
        cell(o, base, SAVE_STACK),
        o.first(cell(o, base, TCO_EXPR)),
        o.first(cell(o, base, TCO_ENV)),
        cell(o, base, ERROR_HANDLER),
    ]
}

/// The LINE, OBJ-META-EXTRA and ALLOC-COUNT spine nodes, cached beside
/// `state_nodes`.
pub fn loc_nodes(o: &Objects, base: Obj) -> [Obj; 3] {
    [
        cell(o, base, LINE),
        cell(o, base, OBJ_META_EXTRA),
        cell(o, base, ALLOC_COUNT),
    ]
}

/// Read one of the named slots.
pub fn get(o: &Objects, base: Obj, n: usize) -> Obj {
    slot(o, base, n)
}

/// Write one of the named slots.
pub fn set(o: &mut Objects, base: Obj, n: usize, v: Obj) {
    set_slot(o, base, n, v)
}

/// The base's ERR, or nil before one is installed. The row is a CELL field,
/// as x-engine-c's is: the slot holds a cell whose first is the ERR.
pub fn err(o: &Objects, base: Obj) -> Obj {
    let c = slot(o, base, ERR);
    if c.is_nil() {
        return NIL;
    }
    o.first(c)
}

pub fn set_err(o: &mut Objects, base: Obj, err: Obj) {
    let c = o.spair(err, NIL);
    set_slot(o, base, ERR, c);
}

/// Prepend to one of the list slots, answering the new head.
///
/// PREPEND, because that is what the contract says: "mark-hook! prepends the
/// callable to the base's mark-hook list", and the cases read the head to check
/// it. Appending would pass a test that only counted.
pub fn push(o: &mut Objects, base: Obj, n: usize, v: Obj) -> Obj {
    let head = slot(o, base, n);
    let cell = o.pair(v, head);
    set_slot(o, base, n, cell);
    cell
}

#[cfg(test)]
mod tests {
    use super::*;

    /// EVERY route in base-paths.x must resolve on a base this engine builds.
    ///
    /// A base with fewer cells than declared routes walks off the end and
    /// answers nil, which reads as "no value" rather than "no such route".
    #[test]
    fn every_declared_route_resolves() {
        let mut o = Objects::new();
        let base = build(&mut o, NIL, EnvId::from_word(crate::obj::Word(0)));
        for (n, name) in ROUTES.iter().enumerate() {
            let c = cell(&o, base, n);
            assert!(
                !c.is_nil(),
                "route `{}` at {} steps walks off the end of the base",
                name,
                n
            );
        }
    }

    /// And the spine is exactly as long as the route list — no spare cells, so a
    /// route added here without a cell fails the test above rather than
    /// silently addressing someone else's slot.
    #[test]
    fn the_spine_is_exactly_as_long_as_the_route_list() {
        let mut o = Objects::new();
        let base = build(&mut o, NIL, EnvId::from_word(crate::obj::Word(0)));
        let last = cell(&o, base, ROUTES.len() - 1);
        assert!(o.rest(last).is_nil(), "the spine has a spare cell");
    }

    #[test]
    fn the_engine_reads_back_what_it_wrote() {
        let mut o = Objects::new();
        let catalogue = o.sym("catalogue-stand-in");
        let base = build(&mut o, catalogue, EnvId::from_word(crate::obj::Word(3)));
        assert_eq!(catalogue_of(&o, base), catalogue);
        assert_eq!(env_of(&o, base), EnvId::from_word(crate::obj::Word(3)));
    }

    /// The environment pair is the first of the first of the first of the
    /// base, `(env . env-root)`: x-lang reads it there from compiled code.
    #[test]
    fn the_environment_pair_sits_where_the_reference_keeps_it() {
        let mut o = Objects::new();
        let env = EnvId::from_word(crate::obj::Word(3));
        let base = build(&mut o, NIL, env);
        let pair = o.first(o.first(o.first(base)));
        assert_eq!(pair, env_pair(&o, base));
        assert_eq!(o.first(pair), env.obj());
        assert_eq!(o.rest(pair), env.obj());
    }

    /// Two bases are distinct spines: writing one must not disturb the other.
    #[test]
    fn bases_do_not_share_cells() {
        let mut o = Objects::new();
        let a = build(&mut o, NIL, EnvId::from_word(crate::obj::Word(1)));
        let b = build(&mut o, NIL, EnvId::from_word(crate::obj::Word(2)));
        assert_eq!(env_of(&o, a), EnvId::from_word(crate::obj::Word(1)));
        assert_eq!(env_of(&o, b), EnvId::from_word(crate::obj::Word(2)));
    }

    /// The ROUTES list and base-paths.x are the same list, and this is what
    /// keeps them so.
    ///
    /// The names live twice — here, beside the slot constants that index them,
    /// and in the contract file x-lang reads. That duplication is deliberate
    /// (a slot constant next to a name read from a file at runtime would be
    /// worse), and it is only safe while something compares them. A route
    /// renamed on one side alone fails here rather than at boot.
    #[test]
    fn the_route_list_is_exactly_what_base_paths_declares() {
        let paths = std::fs::read_to_string("tools/contract/base-paths.x")
            .expect("the engine's own committed paths");
        // Spine rows only: a base-rooted row whose steps are all `r` names a
        // cell of the spine ROUTES builds. A row with an `f` step is DERIVED —
        // it walks INTO a value (env-alist goes through the env object) and
        // owns no spine cell, so it is judged by its own resolution test
        // rather than by this list.
        let rows: Vec<(String, usize, bool)> = paths
            .lines()
            .filter_map(|l| {
                let body = l.trim().strip_prefix('(')?;
                let body = body.split(';').next().unwrap_or("");
                let mut w = body.trim().trim_end_matches(')').split_whitespace();
                let name = w.next()?;
                let root = w.next()?;
                if root != "base" {
                    return None;
                }
                // The first step is `f`, into the spine; the rest walk it.
                let steps: Vec<&str> = w.collect();
                let steps = match steps.split_first() {
                    Some((&"f", rest)) => rest.to_vec(),
                    _ => return Some((name.to_string(), usize::MAX, false)),
                };
                let rs = steps.iter().take_while(|s| **s == "r").count();
                // A row may end in one `r` past its `f` run: it names the rest
                // of a holder the slot keeps, as env-root does.
                let tail = match steps[rs..].split_last() {
                    Some((&"r", init)) if !init.is_empty() => init,
                    _ => &steps[rs..],
                };
                let clean = tail.iter().all(|s| *s == "f");
                Some((name.to_string(), rs, clean))
            })
            .collect();
        // Every spine slot's row leads with exactly its index in `r` steps; a
        // trailing `f` run means the row lands on the value instead of the
        // node, and rows through the env object (env-alist) are judged by
        // their own resolution tests.
        for (i, route) in ROUTES.iter().enumerate() {
            let row = rows
                .iter()
                .find(|(n, _, _)| n == route)
                .unwrap_or_else(|| panic!("no base-paths.x row for route {route}"));
            assert!(
                row.2,
                "route {route}: steps are not r-run, f-run, then at most one r"
            );
            assert_eq!(row.1, i, "route {route}: r-count disagrees with its slot");
        }
    }
}
