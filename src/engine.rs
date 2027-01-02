//! The engine: the context, and how one is built.
//!
//! Mirrors the reference engine's `x-prim.c` — the instruction table is walked
//! once here, each row binding its bare name and filing its coordinate from the
//! SAME primitive object, which is what makes the two incapable of disagreeing.
//!
//! Construction lives apart from evaluation for the reason the C separates them:
//! registering instructions and running them are different jobs, and one of them
//! happens once.

use crate::env::Envs;
use crate::obj::{EnvId, Obj, NIL};
use crate::objects::Objects;
use crate::prim::PrimDef;
use crate::symbols::Symbols;
use std::collections::HashMap;

pub struct Engine {
    pub objects: Objects,
    pub envs: Envs,
    /// Every registered instruction, indexed by the number a primitive object
    /// carries in its data word.
    /// `pub(crate)` because the evaluator lives next door in `eval.rs`: the
    /// table is built here and read there, and those are different jobs in the
    /// same crate.
    pub(crate) prims: Vec<PrimDef>,
    /// THIS engine's own base — the one `%base` answers and the one top-level
    /// forms evaluate in. Other bases made with `base make` are ordinary values.
    pub base: Obj,
    /// Every catalogued instruction as (namespace, method, primitive), the rows
    /// each base files its own catalogue from, as the reference registers the
    /// primitives per base. The primitives are one object whichever base
    /// reaches them; the catalogue spine is the base's, and x-lang files into it.
    pub(crate) coord_prims: Vec<(&'static str, &'static str, Obj)>,
    /// Name-to-primitive for every registered instruction, kept so a new base
    /// can be given the instruction set. A fresh base must evaluate `(+ 2 3)`,
    /// so it is born knowing the machine — what it does NOT get is the host's
    /// definitions.
    pub(crate) prim_bindings: Vec<(Obj, Obj)>,
    /// The `lit` operative itself, the head `quote_values` wraps a value
    /// with. Kept alive by `prim_bindings`.
    pub(crate) lit_prim: Obj,
    /// The input stream. The engine owns it because the PROGRAM arrives on it:
    /// what `io read-char` should answer is whatever is left after the form being
    /// evaluated, which a reader living in main could not be asked.

    /// Sources being LOADED, innermost last.
    ///
    /// `io read` and `io read-char` must answer from the source currently being
    /// read, not from the process's stdin. x-lang's reader handlers depend on
    /// it: `lib/x/type/vector.x` reads a `#(…)` literal's elements by calling
    /// `(io read)` from inside the reader, and while an `include` is running the
    /// thing being read is the FILE.
    ///
    /// Without this the vector handler reached past the file and ate a form off
    /// stdin — so the first form after `(include "lib/x-core.x")` silently
    /// vanished, and the REPL launcher was the form that vanished.
    /// Files `include` holds open while their fd rides the filein row, as
    /// the reference keeps its fd until the pop.
    pub(crate) files: Vec<std::fs::File>,
    /// The live source-FILE counter, updated per evaluated form from its meta
    /// — the reference's `x_eval_field_file`. The line twin lives on the
    /// base's LINE row.
    pub(crate) live_file: i64,
    /// Set once err-line/err-file hold the site of the raise now travelling
    /// up; see `Engine::freeze_raise_site`.
    pub(crate) raise_site_frozen: bool,
    /// Values the EVALUATOR is holding that nothing else points at.
    ///
    /// A form being evaluated came from the reader and lives in a Rust local; a
    /// collection triggered underneath it would free the code that is running.
    /// See `Engine::root_set`.
    pub(crate) roots: Vec<Obj>,
    /// Frames the EVALUATOR is holding, for the same reason and with the same
    /// discipline: an activation frame is named by a Rust local from the moment
    /// it is pushed until its body starts running.
    pub(crate) env_roots: Vec<EnvId>,
    /// Already collecting: a hook's own evaluation must not recurse on hooks.
    pub(crate) in_gc: bool,
    /// Evaluations on the Rust stack RIGHT NOW: the top-of-stack owner check
    /// for the root stack, which a load must not be able to fool.
    pub(crate) active_evals: u32,
    /// Form reads in progress on the Rust stack: a buffer is compacted only
    /// when none is, since a reader holds offsets into its region.
    pub(crate) forms_reading: u32,
    /// Bases displaced by `in_base`, still live while their children run.
    pub(crate) base_stack: Vec<Obj>,
    /// How many `guard` bodies are on the stack.
    ///
    /// The interrupt flag only becomes a STOP while a handler can catch it —
    /// `x_eval_error` with no handler would take down the whole run, so the
    /// reference tests `x_eval_field_error_handler` before raising. That field
    /// is a base slot there; `guard` is Rust-side here, so the depth is the
    /// same question asked of this stack.

    /// Collect every N evaluation steps. Zero — the default — never collects on
    /// its own, which is what `gc/explicit-only` promises.
    pub(crate) gc_stress: u32,
    pub(crate) stress_countdown: u32,
    /// An escape in flight: which continuation is unwinding, and with what.
    ///
    /// A raise carries a value; this says the unwind is an ESCAPE rather than a
    /// condition, which is the difference `guard` must respect. A handler that
    /// caught an escaping continuation would strand it at the wrong depth and
    /// turn a non-local exit into a handled error.
    pub(crate) escaping: Option<(u64, Obj)>,
    pub(crate) next_cont: u64,
    /// The control records in flight — see [`crate::eval::ControlRec`].
    pub(crate) control: Vec<crate::eval::Frame>,
    /// The identity the next control frame takes.
    pub(crate) next_frame: u64,
    /// The environment of the foreign application in flight, for
    /// `jit_eval_arg` — the reference's "base's live env" spelled explicitly.
    pub(crate) jit_env: Option<crate::obj::EnvId>,
    /// One `(callee . args)` cell per depth of foreign application, reused
    /// call after call: the reference builds this cell on the C stack, so a
    /// call to emitted code allocates nothing. Rooted while in use.
    pub(crate) foreign_spines: Vec<Obj>,
    /// How many foreign applications are in flight.
    pub(crate) foreign_depth: usize,
    /// The cells of a call through a stored callable-call routine, one pair
    /// per depth, as `foreign_spines` keeps one: `(handler . operands)` and
    /// `operands`, `(operator . args)`. Rooted while in use.
    pub(crate) call_cells: Vec<(Obj, Obj)>,
    /// How many calls through a stored callable-call routine are in flight.
    pub(crate) call_depth: usize,
    /// Every capture's snapshot, keyed by continuation id. Purged when the
    /// continuation object itself is swept.
    pub(crate) cont_snapshots: std::collections::HashMap<u64, crate::eval::ContSnapshot>,
    /// Each base's own symbol table, parked while another base is running.
    ///
    /// A base is an interpreter context and interns for itself; this is where
    /// the context that is NOT currently executing keeps its table.
    pub(crate) base_syms: HashMap<Obj, Symbols>,
    /// The allocation ceiling, once armed.
    ///
    /// Checked per FORM rather than per allocation: the guard exists to stop a
    /// runaway before it takes the machine down, and a check in `alloc` would
    /// mean threading a Result through every constructor to catch something
    /// that is not a value error.
    pub(crate) alloc_limit: Option<usize>,
    /// The one end-of-input sentinel, bound to every base as `%token-eof`.
    ///
    /// SHARED across bases, like the reference's static — asked and confirmed:
    /// a child base's `%token-eof` is `(obj same?)` to the host's. It has to be.
    /// The REPL compares what `io repl-read` answered against the name it can
    /// see, and if a child's sentinel were a different object the comparison
    /// would silently never match, turning end-of-input into an infinite loop.
    pub(crate) token_eof: Obj,
    /// The object `%sigint-flag` names.
    ///
    /// A signal handler cannot write it — it may touch only async-signal-safe
    /// state — so the handler sets an atomic and the eval loop publishes it
    /// here, between forms. That is soon enough: x-lang's own case reads the
    /// flag in the form AFTER the one that raises.
    pub(crate) sigint_flag: Obj,
    /// What the last collection freed, summed over its sweep phases.
    pub(crate) last_freed: usize,
    /// A raise from an engine routine run through a slot door, held while
    /// the foreign code that called the door returns to the engine.
    pub(crate) slot_error: Option<crate::diag::Cond>,
}

/// The kinds whose types carry an engine call handler, and which. `FLAG_WRAP`
/// shares the procedure handler: one type, the flag on the object, as the
/// reference has it.
/// The EXPRESSION LAYER's version, which `x-version` reports.
///
/// Not this crate's version, and the distinction is the reference engine's:
/// x-version is ext/x-expr's X_VERSION, while which release of x-lang an
/// engine belongs to is `x-release`. This engine has no separate expression
/// crate, so it reports the release of ext/x-expr that x-engine-c builds
/// (0.2.0, x-engine-c #138).
pub const X_EXPR_VERSION: &str = "0.2.0";

impl Engine {
    pub fn new() -> Self {
        let mut e = Engine {
            objects: Objects::new(),
            envs: Envs::new(),
            prims: Vec::new(),
            base: NIL,
            coord_prims: Vec::new(),
            prim_bindings: Vec::new(),
            lit_prim: NIL,

            files: Vec::new(),
            live_file: 0,
            raise_site_frozen: false,
            roots: Vec::new(),
            env_roots: Vec::new(),
            in_gc: false,
            active_evals: 0,
            forms_reading: 0,
            base_stack: Vec::new(),

            gc_stress: std::env::var("X_GC_STRESS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            stress_countdown: std::env::var("X_GC_STRESS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            escaping: None,
            next_cont: 1,
            control: Vec::new(),
            next_frame: 1,
            jit_env: None,
            foreign_spines: Vec::new(),
            foreign_depth: 0,
            call_cells: Vec::new(),
            call_depth: 0,
            cont_snapshots: std::collections::HashMap::new(),
            base_syms: HashMap::new(),
            alloc_limit: None,

            token_eof: NIL,
            sigint_flag: NIL,
            last_freed: 0,
            slot_error: None,
        };

        // One pass over the whole instruction set. Each row contributes its bare
        // name and its coordinate from THE SAME primitive object, which is what
        // makes a coordinate and its bare binding incapable of disagreeing.
        let mut coords: Vec<(&'static str, &'static str, Obj)> = Vec::new();
        for def in crate::prims::all() {
            let idx = e.prims.len();
            e.prims.push(def);
            let obj = e.objects.prim(idx);
            if let Some(name) = def.bare {
                let sym = e.objects.sym_shared(name);
                e.prim_bindings.push((sym, obj));
                if name == crate::vocabulary::LIT {
                    e.lit_prim = obj;
                }
            }
            if let Some((ns, m)) = def.coord {
                // Namespace and method names too: the catalogue is walked with
                // symbols read in whichever base is asking.
                let _ = e.objects.sym_shared(ns);
                let _ = e.objects.sym_shared(m);
                coords.push((ns, m, obj));
            }
        }
        e.coord_prims = coords;

        // The types' own render handler: in the table so it is callable,
        // deliberately outside the catalogue and bound nowhere.
        let render_idx = e.prims.len();
        e.prims.push(crate::prims::io::ENGINE_RENDER);
        let _ = render_idx;

        // The integer token type's states and reader — same arrangement. The
        // state objects go into the store so a state can answer its successor.
        for (i, def) in crate::prims::tok::INT_STATES.iter().enumerate() {
            let idx = e.prims.len();
            e.prims.push(*def);
            e.objects.int_states[i] = e.objects.prim(idx);
        }
        let idx = e.prims.len();
        e.prims.push(crate::prims::tok::INT_READ);
        e.objects.int_read = e.objects.prim(idx);
        let idx = e.prims.len();
        e.prims.push(crate::prims::tok::BUILTIN_SYNTAX);
        e.objects.builtin_syntax = e.objects.prim(idx);

        // The eval handlers: what a SYMBOL and a LIST mean when evaluated,
        // registered on the types like every other handler — the machine reads
        // the type word and calls what it finds.
        for (i, def) in crate::prims::core::EVAL_HANDLERS.iter().enumerate() {
            let idx = e.prims.len();
            e.prims.push(*def);
            e.objects.eval_handlers[i] = e.objects.prim(idx);
        }
        // The callable ENTRIES: the rows a constructor stamps into slot 0.
        // Minted before anything can build a closure, because the very first
        // base's bindings are built out of callables.
        for (i, def) in crate::prims::core::CALL_ENTRIES.iter().enumerate() {
            let idx = e.prims.len();
            e.prims.push(*def);
            e.objects.entry_words[i] = crate::obj::Word::from_usize(idx);
        }
        // And the one call door every callable kind's type carries.
        let idx = e.prims.len();
        e.prims.push(crate::prims::core::CALLABLE_CALL);
        e.objects.callable_call_handler = e.objects.prim(idx);
        // The LIST type's own call handler: indexing and slicing.
        let idx = e.prims.len();
        e.prims.push(crate::prims::core::LIST_CALL);
        e.objects.list_call_handler = e.objects.prim(idx);
        // The STRING type's: a byte, or a run of them.
        let idx = e.prims.len();
        e.prims.push(crate::prims::core::STR_CALL);
        e.objects.str_call_handler = e.objects.prim(idx);

        // The `%isa-values` objects, made BEFORE the first base, because every
        // base binds them and the root base is made the same way as any other.
        e.token_eof = e.objects.token_eof();
        e.sigint_flag = e.objects.int(0);

        // The engine's own base is made the same way as any other. It differs
        // only in being the one the read-eval loop uses.
        e.base = e.make_base();
        e.objects.base = e.base;
        e.objects.state_nodes = crate::base::state_nodes(&e.objects, e.base);
        e.objects.loc_nodes = crate::base::loc_nodes(&e.objects, e.base);
        e.register_builtin_types();
        e
    }

    /// File every builtin type in the base's `type-alist`, keyed by the handle
    /// `type of` answers.
    ///
    /// The library reaches a type's type ONLY through this table:
    /// `lib/x/boot/printer.x` looks a handle up with
    /// `(%registry-assoc-rest handle (first %reflect-type-alist-cell))` and then
    /// pushes its render handler into the type it gets back.
    ///
    /// An empty table does not fail politely. The lookup answers nil,
    /// `%reflect-step` nil-propagates as designed, and `%set-first!` then writes
    /// through NIL — so booting printer.x corrupted the heap and `#f` itself came
    /// out truthy, which sent every later branch the wrong way with nothing
    /// raised. The table has to be populated before any library loads.
    ///
    /// Handle and type are the SAME object here, because `type of` answers the
    /// type object itself; the reference keys by a separate sentinel. The alist
    /// layout is what matters to the library, not which of the two it holds.
    fn register_builtin_types(&mut self) {
        // One representative value per kind, and EVERY kind the library can
        // name — not just the ones it files render handlers for. A missing entry
        // does not surface where it is missing: `lib/x/type/convert.x` looks the
        // PTR type up, gets nil, and writes a conversion alist through it, after
        // which an unrelated `def-class` fails hundreds of lines later naming a
        // symbol that has nothing to do with it.
        let one = self.objects.int(1);
        let samples = [
            self.objects.int(0),
            self.objects.str_new(""),
            // A SYMBOL — the sample only has to have the type.
            self.objects.sym_shared(crate::vocabulary::TRUE),
            self.objects.char_new(65),
            self.objects.false_obj(),
            self.objects.pair(one, NIL),
            self.objects.ptr(crate::obj::Addr::new(0)),
            self.objects.foreign(0),
            {
                let scratch = self.envs.push_root(&mut self.objects);
                self.objects.env_obj(scratch)
            },
        ];
        for v in samples {
            let _ = self.objects.obj_type(v);
        }
        // The callables and the reader's own kinds too. A type made only when
        // something first asks for it leaves every object allocated BEFORE that
        // ask carrying a nil type word, and the library reads that word
        // directly — so the ask has to happen here, before any of them exist.
        let base = self.base;
        // REVERSED: the alist grows by prepending, so the kinds filed last
        // sit at its head — and the stamp walk runs per allocation, so the
        // hottest kinds (INT, PAIR at the list's front) belong there.
        for (flags, _) in crate::objects::STAMPED_KINDS.iter().rev() {
            self.objects.builtin_type_in(base, *flags);
        }

        // BACKFILL the allocations that predate the types. Everything made
        // during registration — every vocabulary symbol among them — was
        // stamped nil because its type did not exist yet, and the library
        // reads the raw word: the printer renders a nil-typed value as
        // NOTHING, so every instruction-name symbol (`+`, `tok`, `q`)
        // printed as empty while a symbol interned after boot printed fine.
        // One walk of the young heap closes the gap.
        //
        // `#t` is exempt: the reference leaves it nil-typed, and the printer
        // renders it by identity before the type dispatch.
        let t_true = self.objects.true_obj();
        let mut at = self.objects.heap_chain;
        while !at.is_nil() {
            if at != t_true && self.objects.type_of_word(at).is_nil() {
                let flags = self.objects.flags(at);
                let t = self.objects.builtin_type_in(base, flags);
                self.objects.set_type_word(at, t);
            }
            at = self.objects.chain_next(at);
        }
        self.install_err(base);
    }

    /// FRESH builtin types for a new base, as `x_type_*_register(child, child)`
    /// builds them: a child's types are its own — handles do not intern into
    /// the parent, and a handler pushed on a child type is invisible outside
    /// it. The printable kinds carry the engine's render handler, which is the
    /// C-registration handler the library's boot pushes shadow on a base that
    /// boots one; a child base never does, so this is what its stacks hold.
    fn file_fresh_builtin_types(&mut self, base: Obj) {
        for (flags, _) in crate::objects::STAMPED_KINDS.iter().rev() {
            self.objects.builtin_type_in(base, *flags);
        }
        self.install_err(base);
    }

    /// The ERR type and the base's one instance of it, as `x_type_err_register`
    /// makes them. An ERR is two units, (code . subject), each a string atom
    /// an engine raise rewrites in place, so a raise allocates nothing. Its IO
    /// stacks boot empty: the wording is the language's (x-lang's err-io.x).
    fn install_err(&mut self, base: Obj) {
        if !crate::base::err(&self.objects, base).is_nil() {
            return;
        }
        let name = self.objects.handle("ERR");
        let t = self.objects.type_new(name, NIL);
        self.file_type_in(base, t);
        let err = self.objects.instance(t, 2);
        let code = self.objects.error_atom();
        let subject = self.objects.error_atom();
        self.objects.set_data(err, 0, code.word());
        self.objects.set_data(err, 1, subject.word());
        crate::base::set_err(&mut self.objects, base, err);
    }

    /// Arm the extended-meta policy at two units — source line and file id —
    /// which is `x-cli.c`'s `obj_meta_extra = 2`.
    pub fn arm_source_meta(&mut self) {
        let base = self.base;
        crate::base::set_cell_int(&mut self.objects, base, crate::base::OBJ_META_EXTRA, 2);
    }

    /// The TYPE a handle names, resolved through the base's type-alist.
    ///
    /// The alist is the library's index and the only complete one: a type
    /// `make-type` built lives there and nowhere else. A value that is already a
    /// type passes through, so callers need not know which they hold.
    pub(crate) fn resolve_type(&mut self, t: Obj) -> Obj {
        let base = self.base;
        self.resolve_type_in(base, t)
    }

    /// Resolve against a NAMED base — the threaded-`p_base` spelling.
    pub(crate) fn resolve_type_in(&mut self, base: Obj, t: Obj) -> Obj {
        if !self.objects.is_handle(t) {
            return t;
        }
        let alist = crate::base::get(&self.objects, base, crate::base::TYPE_ALIST);
        let mut at = alist;
        while self.objects.is_cell(at) {
            let entry = self.objects.first(at);
            if self.objects.is_cell(entry) && self.objects.first(entry) == t {
                return self.objects.rest(entry);
            }
            at = self.objects.rest(at);
        }
        // Unknown handle: hand it back rather than nil, so a caller storing it
        // keeps what it was given instead of silently losing the type.
        t
    }

    pub(crate) fn file_type_in(&mut self, base: Obj, t: Obj) {
        // Keyed by the HANDLE, valued by the TYPE — the layout x-lang walks:
        // `type by-atom` is handed what `type of` answered and expects the type
        // back.
        let handle = self.objects.handle_of_type(t);
        let entry = self.objects.spair(handle, t);
        let head = crate::base::get(&self.objects, base, crate::base::TYPE_ALIST);
        let cell = self.objects.spair(entry, head);
        crate::base::set(&mut self.objects, base, crate::base::TYPE_ALIST, cell);
    }

    /// Build the catalogue: `((ns . ((method . prim) ...)) ...)`, the layout
    /// x-lang walks the base to find. Namespace and method symbols are interned, so the
    /// lookups the prelude performs are pointer comparisons.
    ///
    /// LIST pairs throughout, as x_prims_file builds it with x_mklist: the
    /// catalogue is data x-lang walks with `List map`, and `prim-reg!` prepends
    /// list pairs onto the engine's own entries, so a structural cell there
    /// ends the list partway.
    fn file_catalogue(&mut self) -> Obj {
        let rows = self.coord_prims.clone();
        let mut namespaces: Vec<(&str, Vec<(&str, Obj)>)> = Vec::new();
        for &(ns, m, o) in &rows {
            match namespaces.iter_mut().find(|(n, _)| *n == ns) {
                Some((_, ms)) => ms.push((m, o)),
                None => namespaces.push((ns, vec![(m, o)])),
            }
        }
        let mut cat = NIL;
        for (ns, ms) in namespaces.iter().rev() {
            let mut methods = NIL;
            for (m, o) in ms.iter().rev() {
                let msym = self.objects.sym(m);
                let entry = self.objects.pair(msym, *o);
                methods = self.objects.pair(entry, methods);
            }
            let nsym = self.objects.sym(ns);
            let nsentry = self.objects.pair(nsym, methods);
            cat = self.objects.pair(nsentry, cat);
        }
        cat
    }

    /// A fresh base: a rootless environment carrying the instruction set, and a
    /// base spine naming it.
    ///
    /// ROOTLESS is the whole of the sandbox. The new frame has no parent, so a
    /// name defined in the host is genuinely unbound inside it — that is
    /// x-lang's isolation story, and `base bind` is how a host hands in exactly
    /// what it chooses.
    ///
    /// The instruction set IS given, because a fresh base must evaluate
    /// `(+ 2 3)`. A sandbox withholds the host's definitions, not the machine.
    pub fn make_base(&mut self) -> Obj {
        // The engine's own base: registration has not run yet, so nothing is
        // stamped, and registration files the types itself.
        if self.objects.base.is_nil() {
            let env = self.furnish_root_env();
            let cat = self.file_catalogue();
            let base = crate::base::build(&mut self.objects, cat, env);
            self.set_sigint_row(base);
            self.base_syms.insert(base, Symbols::new());
            return base;
        }
        // A child is filled with the child running, as the reference fills
        // one on its own base: every typed object in it carries the child's
        // types, never its maker's, whose handlers close over the maker's
        // environment. `in_base` files its symbol table, which starts empty:
        // a fresh base interns for itself, and a symbol the host interned
        // before the child existed is a different object inside it.
        let base = crate::base::shell(&mut self.objects);
        self.in_base(base, |e| {
            e.file_fresh_builtin_types(base);
            let env = e.furnish_root_env();
            let cat = e.file_catalogue();
            crate::base::fill(&mut e.objects, base, cat, env);
            e.set_sigint_row(base);
        });
        base
    }

    /// The sigint row holds the SAME object %sigint-flag is bound to.
    fn set_sigint_row(&mut self, base: Obj) {
        let f = self.sigint_flag;
        crate::base::set(&mut self.objects, base, crate::base::SIGINT, f);
    }

    /// The name an instruction-set row is bound under in the base being
    /// furnished: the shared symbol in the engine's own base, and the made
    /// base's own symbol in one `base make` made.
    fn base_sym(&mut self, name: &str) -> Obj {
        if self.objects.symbols.own_all() {
            self.objects.sym(name)
        } else {
            self.objects.sym_shared(name)
        }
    }

    /// A new root environment carrying the instruction set.
    fn furnish_root_env(&mut self) -> EnvId {
        let env = self.envs.push_root(&mut self.objects);

        // `#t` and `#f` are instruction-level too: a form read in the host and
        // evaluated in a child must find them. They are `%isa-values` rows in
        // their own right, which is why they are declared and not merely bound.
        let t = self.base_sym(crate::vocabulary::TRUE);
        let to = self.objects.true_obj();
        self.envs.bind(&mut self.objects, env, t, to);
        let f = self.base_sym(crate::vocabulary::FALSE);
        let fo = self.objects.false_obj();
        self.envs.bind(&mut self.objects, env, f, fo);

        // --- the identity values -------------------------------------------
        // x-lang's `meta/identity` capability, and it is CORE: an engine that
        // cannot say which release it is cannot be pinned against, and a pinned
        // amalgam from one release booting on another is the segfault (#435)
        // that put these here.
        //
        // `x-version` is the EXPRESSION LAYER's version and rightly stable;
        // `x-release` is which release of x-lang this engine is, stamped from
        // the environment at build time. They are deliberately different
        // numbers: before the reference engine separated them, two releases
        // whose sources never changed reported identically.
        for (name, text) in [
            (crate::vocabulary::X_MACHINE, env!("X_MACHINE")),
            (crate::vocabulary::X_VERSION, X_EXPR_VERSION),
            (crate::vocabulary::X_RELEASE, env!("X_RELEASE")),
        ] {
            let sym = self.base_sym(name);
            let v = self.objects.str_new(text);
            self.envs.bind(&mut self.objects, env, sym, v);
        }
        // The `%isa-values` rows: names an engine binds to OBJECTS rather than
        // to callables. They belong here, with the rest of the instruction set,
        // because the reference binds them into every base — asked directly, and
        // a child base sees both. Binding them only to the root left a sandbox
        // able to run the machine but not to see a signal or an end of input.
        //
        // The objects themselves are SHARED, not copied per base, which is also
        // what the reference does: a child's `%sigint-flag` is `(obj same?)` to
        // the host's, so a signal is visible from wherever it is observed.
        let eof = self.base_sym(crate::vocabulary::TOKEN_EOF);
        let (t, f) = (self.token_eof, self.sigint_flag);
        self.envs.bind(&mut self.objects, env, eof, t);
        let flag = self.base_sym(crate::vocabulary::SIGINT_FLAG);
        self.envs.bind(&mut self.objects, env, flag, f);

        for (sym, obj) in self.prim_bindings.clone() {
            let sym = if self.objects.symbols.own_all() {
                let name = self.objects.sym_name(sym);
                self.objects.sym(&name)
            } else {
                sym
            };
            self.envs.bind(&mut self.objects, env, sym, obj);
        }
        env
    }
    /// Run `f` with `base` current: its symbol table installed and the engine's
    /// base field pointing at it, both restored afterwards. Identity when
    /// `base` is already current — the active table lives on `Objects` and the
    /// map holds only DISPLACED tables, so re-entering the running base must
    /// not swap. The displaced base rides `base_stack`, which the collector
    /// roots: a host base may have no other reference while a child runs.
    ///
    /// The displaced TABLE goes in the map under the displaced base, which the
    /// collector roots as it roots every table there. Held anywhere else, a
    /// collection the child runs frees the host's interned-but-unbound
    /// symbols, and the host's table names freed objects when it is back.
    pub fn in_base<T>(&mut self, base: Obj, f: impl FnOnce(&mut Self) -> T) -> T {
        if base == self.base {
            return f(self);
        }
        let table = self.base_syms.remove(&base).unwrap_or_default();
        let outer = self.objects.swap_symbols(table);
        self.base_syms.insert(self.base, outer);
        self.base_stack.push(self.base);
        let prev = std::mem::replace(&mut self.base, base);
        // The stamp source and the state nodes follow — the reference's
        // p_base is one pointer.
        self.objects.base = base;
        let fresh = crate::base::state_nodes(&self.objects, base);
        let outer_nodes = std::mem::replace(&mut self.objects.state_nodes, fresh);
        let fresh_loc = crate::base::loc_nodes(&self.objects, base);
        let outer_loc = std::mem::replace(&mut self.objects.loc_nodes, fresh_loc);
        let result = f(self);
        self.base = prev;
        self.objects.base = prev;
        self.objects.state_nodes = outer_nodes;
        self.objects.loc_nodes = outer_loc;
        self.base_stack.pop();
        let outer = self.base_syms.remove(&prev).unwrap_or_default();
        let inner = self.objects.swap_symbols(outer);
        self.base_syms.insert(base, inner);
        result
    }

    /// The environment a base names, through the base's own committed route.
    pub fn base_env(&self, base: Obj) -> EnvId {
        crate::base::env_of(&self.objects, base)
    }

    /// The environment top-level forms evaluate in: this engine's own base.
    ///
    /// NOT a privileged "global" frame. Since `base make` exists, the engine's
    /// own context is simply the first base, and treating it as a special outer
    /// scope would make the host a parent of every sandbox.
    pub fn root_env(&self) -> EnvId {
        self.base_env(self.base)
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base;
    use crate::prims;

    /// EVERY row in the instruction set must be reachable after registration.
    /// A row that registered nothing would sit in the table consuming an index
    /// while being uncallable, and nothing else would notice.
    #[test]
    fn every_registered_row_is_reachable() {
        let mut e = Engine::new();
        let env = e.root_env();
        for def in prims::all() {
            if let Some(name) = def.bare {
                let sym = e.objects.sym_shared(name);
                assert!(
                    e.envs.lookup(&e.objects, env, sym).is_some(),
                    "`{}` registered but not bound",
                    name
                );
            }
        }
    }

    /// The bare binding and the catalogue entry are ONE object, because they come
    /// from one row. Two separately-made primitives would behave alike and fail
    /// this, which is the failure x-lang's suite looks for.
    #[test]
    fn a_bare_name_and_its_coordinate_are_the_same_object() {
        let mut e = Engine::new();
        let env = e.root_env();
        let catalogue = base::catalogue_of(&e.objects, e.base);
        for def in prims::all() {
            let (Some(name), Some((ns, m))) = (def.bare, def.coord) else {
                continue;
            };
            let bare = {
                let sy = e.objects.sym(name);
                e.envs.lookup(&e.objects, env, sy)
            }
            .expect("bound");
            let filed = lookup_coord(&mut e, catalogue, ns, m).expect("filed");
            assert_eq!(bare, filed, "`{}` and ({} {}) differ", name, ns, m);
        }
    }

    /// The catalogue is a list of lists to its last cell, as x_prims_file
    /// builds it: x-lang walks it with `List map` and files its own entries
    /// onto it with list pairs.
    #[test]
    fn the_catalogue_is_list_pairs_throughout() {
        let e = Engine::new();
        let catalogue = base::catalogue_of(&e.objects, e.base);
        let o = &e.objects;
        let mut cur = catalogue;
        while !cur.is_nil() {
            assert!(o.is_pair(cur), "a catalogue spine cell");
            let dom = o.first(cur);
            assert!(o.is_pair(dom), "a domain cell");
            let mut m = o.rest(dom);
            while !m.is_nil() {
                assert!(o.is_pair(m), "a method spine cell");
                assert!(o.is_pair(o.first(m)), "a method entry");
                m = o.rest(m);
            }
            cur = o.rest(cur);
        }
    }

    /// A collection run while a child base is current keeps the host's
    /// symbols: a name the host interned and never bound has no reference but
    /// its table, and that table is displaced while the child runs.
    #[test]
    fn a_collection_in_a_child_keeps_the_host_symbols() {
        let mut e = Engine::new();
        let host = e.base;
        let s = e.objects.sym("zz-interned-never-bound");
        let child = e.make_base();
        e.root_push(child);
        e.in_base(child, |e| e.collect());
        assert_eq!(e.base, host);
        assert!(!e.objects.is_freed(s), "the host's symbol was swept");
        assert_eq!(e.objects.sym("zz-interned-never-bound"), s);
        assert_eq!(e.objects.sym_name(s), "zz-interned-never-bound");
    }

    fn lookup_coord(e: &mut Engine, catalogue: Obj, ns: &str, m: &str) -> Option<Obj> {
        let (nsym, msym) = (e.objects.sym(ns), e.objects.sym(m));
        let methods = e
            .objects
            .list(catalogue)
            .find(|&entry| e.objects.first(entry) == nsym)
            .map(|entry| e.objects.rest(entry))?;
        e.objects
            .list(methods)
            .find(|&entry| e.objects.first(entry) == msym)
            .map(|entry| e.objects.rest(entry))
    }

    /// A fresh engine's base is a base like any other: `base make` and the
    /// engine's own context are built by the same function, so a route missing
    /// from one is missing from both.
    #[test]
    fn the_engines_own_base_carries_every_route() {
        let mut e = Engine::new();
        for b in [e.base, e.make_base()] {
            for (n, name) in base::ROUTES.iter().enumerate() {
                let mut at = e.objects.first(b);
                for _ in 0..n {
                    at = e.objects.rest(at);
                }
                assert!(!at.is_nil(), "route `{}` missing from a base", name);
            }
        }
    }

    /// `#t` and `#f` are bound in every base, or a fresh one could not run a
    /// `match`.
    #[test]
    fn a_fresh_base_knows_true_and_false() {
        let mut e = Engine::new();
        let b = e.make_base();
        let env = e.base_env(b);
        for name in ["#t", "#f"] {
            let found = e.in_base(b, |e| {
                let sym = e.objects.sym(name);
                e.envs.lookup(&e.objects, env, sym).is_some()
            });
            assert!(found, "`{}` unbound", name);
        }
    }

    /// A made base interns an instruction's name for itself, as the reference
    /// does: the name it reads is its own symbol, carrying its own type, and
    /// it is bound there.
    #[test]
    fn a_made_base_binds_its_own_instruction_names() {
        let mut e = Engine::new();
        let host = e.objects.sym("first");
        let host_type = e.objects.type_of_word(host);
        let b = e.make_base();
        let env = e.base_env(b);
        let (own, own_type, bound) = e.in_base(b, |e| {
            let own = e.objects.sym("first");
            let bound = e.envs.lookup(&e.objects, env, own).is_some();
            (own, e.objects.type_of_word(own), bound)
        });
        assert_ne!(own, host);
        assert_ne!(own_type, host_type);
        assert!(bound);
    }

    /// A reused cell starts with no source stamp: the pair `pair` makes at
    /// run time answers no line, though its cell last held a read form.
    #[test]
    fn a_reused_cell_carries_no_stamp() {
        let mut e = Engine::new();
        e.arm_source_meta();
        let stamped = e.objects.pair(NIL, NIL);
        e.objects.stamp_meta(stamped, 35, 0);
        e.collect();
        let fresh = e.objects.pair(NIL, NIL);
        assert_eq!(fresh, stamped, "the freed cell is the one reused");
        assert_eq!(
            (e.objects.meta_i(fresh, 0), e.objects.meta_i(fresh, 1)),
            (0, 0)
        );
    }

    /// A spine quoted while a child runs evaluates in the host's environment,
    /// as the tokenizer evaluates a child's handlers against its caller's, and
    /// in the child's own.
    #[test]
    fn a_spine_quoted_in_a_child_evaluates_in_either_base() {
        let mut e = Engine::new();
        let host_env = e.root_env();
        let b = e.make_base();
        let child_env = e.base_env(b);
        let (in_host, in_child) = e.in_base(b, |e| {
            let x = e.objects.sym("x");
            let spine = e.quote_values(&[x]);
            let q = e.objects.first(spine);
            (e.eval(q, host_env).unwrap(), e.eval(q, child_env).unwrap())
        });
        let x = e.in_base(b, |e| e.objects.sym("x"));
        assert_eq!((in_host, in_child), (x, x));
    }

    /// A spine quoted while a token base runs evaluates in a made base's
    /// environment, as `tok read-str` runs a made base's handlers in the
    /// token base against the made base's environment.
    #[test]
    fn a_spine_quoted_in_a_token_base_evaluates_in_a_child() {
        let mut e = Engine::new();
        let b = e.make_base();
        let child_env = e.base_env(b);
        let make_tok = e
            .eval_str(&format!(
                "{}\n(%coord (lit base) (lit make-tok))",
                crate::testkit::CATALOGUE
            ))
            .unwrap();
        let env = e.root_env();
        let tb = e.call_with_values(make_tok, &[], env).unwrap();
        let x = e.in_base(b, |e| e.objects.sym("x"));
        let got = e.in_base(tb, |e| {
            let spine = e.quote_values(&[x]);
            let q = e.objects.first(spine);
            e.eval(q, child_env)
        });
        assert_eq!(got.ok(), Some(x));
    }
}
