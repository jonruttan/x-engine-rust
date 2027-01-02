//! Mark and sweep.
//!
//! # What the contract allows
//!
//! Two guarantees this engine declares shape the whole design.
//! `gc/explicit-only` means a collection happens when x-lang asks and at no
//! other time, so nothing has to survive a collection it did not expect.
//! `gc/non-moving` means an object's address never changes, so a sweep can only
//! RECLAIM space, never compact it — a freed object's words go on a free list
//! for an allocation of exactly that size.
//!
//! # Why an object can be found at all
//!
//! The heap is a flat `Vec<u64>` with no object table, so every allocation is
//! threaded onto a chain through header word 0 (see
//! `tools/contract/obj-layout.x`). Sweeping walks that chain.
//!
//! # The part that is conservative, and why
//!
//! Most kinds say exactly which of their words are references: a pair has two, a
//! closure has two and an environment id, a string has a byte offset that is not
//! an object at all. INSTANCES do not. `(obj make TYPE n)` gives x-lang n words
//! it writes what it likes into — `lib/x/type/vector.x` stores a length in slot
//! 0 and elements after it — and the reference engine reads a per-type `units`
//! count and a mark handler to tell them apart.
//!
//! This engine does not have those yet, so an instance's words are traced
//! CONSERVATIVELY: a word is followed only if it could be an object here — in
//! range and correctly aligned.
//!
//! That licence is NARROW. Conservative tracing of kinds with known layouts is
//! unsound, not merely wasteful: a word that passes the plausibility test may
//! point into the MIDDLE of an object, and marking it writes the mark bit over
//! whatever lives there. Conservatism is only safe where the alternative is not
//! knowing, which is instances; everywhere else the layout is known and
//! precision is both cheaper and correct.

use crate::obj::{EnvId, Obj, Word};
use crate::objects::{
    Objects, FLAG_BUF, FLAG_BUFMARKS, FLAG_FALSE, FLAG_FN, FLAG_ITER, FLAG_OP, FLAG_PAIR,
    FLAG_SPAIR, FLAG_WRAP,
};

/// The mark, kept in a spare bit of the flags word.
///
/// The flags x-lang reads are small — the widest is `0x100000` — and it masks
/// what it wants (`%obj-flag-attr-mask`). The top bit is free, and using it
/// means the mark costs no extra memory and is cleared by the same sweep that
/// reads it.
const MARK: u64 = 1 << 63;

/// Written over a swept object's flags when poisoning is on. No real flags word
/// has this value, so reading one is proof of a use-after-free.
///
/// This is how the missing roots were found rather than argued about: with
/// reuse disabled, a freed object that something still holds keeps the poison,
/// and the next read of it traps with a backtrace naming the exact primitive.
pub const POISON: u64 = 0x0BAD_0BAD_0BAD_0BAD;

/// The flags word of every swept chunk (poison mode stamps `POISON` instead).
/// No live object carries it, so "is this address free right now?" is one
/// word read — the collector's map purge asks it per map key.
pub const FREED: u64 = 0x0DEAD_0DEAD_0DEAD;

impl Objects {
    /// Is this address a swept chunk right now? One flags-word read; sound
    /// between a sweep and the next allocation, which is when the purge runs.
    pub(crate) fn is_freed(&self, o: Obj) -> bool {
        let f = self.flags_word(o);
        f == FREED || f == POISON
    }

    pub(crate) fn flags_word(&self, o: Obj) -> u64 {
        self.heap
            .word(o.addr().plus(crate::objects::SLOT_FLAGS * 8))
            .raw()
    }

    fn set_flags_word(&mut self, o: Obj, w: u64) {
        self.heap
            .set_word(o.addr().plus(crate::objects::SLOT_FLAGS * 8), Word(w));
    }

    pub(crate) fn is_marked(&self, o: Obj) -> bool {
        self.flags_word(o) & MARK != 0
    }

    fn set_bit(&mut self, o: Obj, bit: u64) {
        let w = self.flags_word(o);
        self.set_flags_word(o, w | bit);
    }

    pub(crate) fn clear_mark(&mut self, o: Obj) {
        let w = self.flags_word(o);
        self.set_flags_word(o, w & !MARK);
    }

    /// What base `b`'s root chain holds, onto `stack` — the reference's
    /// x_heap_root_chain_mark. The chain's cells are off the heap, on the
    /// machine stack of a compiled frame, linked through their heap word
    /// from the head in the heap-root-chain row; each is a pair whose two
    /// words are what the frame holds. They are read where they stand and
    /// never marked, since no flag may be written into a frame.
    pub(crate) fn root_chain_into(&self, b: Obj, stack: &mut Vec<Obj>) {
        let field = crate::base::slot(self, b, crate::base::HEAP_ROOT_CHAIN);
        if field.is_nil() {
            return;
        }
        let w = crate::obj::WORD as u64;
        let data = crate::objects::META_LEN * w;
        let mut node = self.data(field, 0).raw();
        while node != 0 {
            stack.push(Word(x_engine_foreign::read_word(node + data)).as_obj());
            stack.push(Word(x_engine_foreign::read_word(node + data + w)).as_obj());
            node = x_engine_foreign::read_word(node + crate::objects::SLOT_HEAP * w);
        }
    }

    /// Clear `bit` on every object on the allocation chain — the reference's
    /// x_heap_chain_clear. It reaches what became garbage since a tree mark,
    /// which no walk from a root can find.
    pub(crate) fn chain_clear(&mut self, bit: u64) {
        let mut at = self.heap_chain;
        while !at.is_nil() {
            let w = self.flags_word(at);
            self.set_flags_word(at, w & !bit);
            at = self.chain_next(at);
        }
    }

    /// The next object on the allocation chain.
    pub(crate) fn chain_next(&self, o: Obj) -> Obj {
        self.heap
            .word(o.addr().plus(crate::objects::SLOT_HEAP * 8))
            .as_obj()
    }

    fn set_chain_next(&mut self, o: Obj, next: Obj) {
        self.heap
            .set_word(o.addr().plus(crate::objects::SLOT_HEAP * 8), next.word());
    }

    /// Could this word be an object in this heap?
    ///
    /// Yes only for the start of an allocation: a word that merely carries
    /// the magic bit may sit inside a string's bytes, and the mark written
    /// through it lands in the text.
    pub(crate) fn plausible(&self, w: u64) -> bool {
        self.heap.fits(w, crate::objects::META_LEN) && self.is_start(w)
    }

    /// Does an object's claimed data extent fit inside the heap? True for
    /// every real object; a conservative hit on a word run that is not one
    /// fails it and is marked without traversal.
    fn extent_ok(&self, o: Obj, n: u64) -> bool {
        crate::objects::META_LEN
            .checked_add(n)
            .is_some_and(|words| self.heap.fits(o.word().raw(), words))
    }

    /// Mark everything reachable from `stack`. One walk: an environment is
    /// heap data — a holder whose slots are its chain, its parent holder and
    /// its base — so a closure's captured env traces like any other slot.
    pub(crate) fn mark(&mut self, stack: &mut Vec<Obj>) {
        self.tree_mark(stack, MARK);
    }

    /// Set `bit` on everything reachable from `stack` — the reference's
    /// x_heap_tree_mark, whose flag is a parameter. The bit doubles as the
    /// visited test, so a bit already set on an object stops the walk there.
    pub(crate) fn tree_mark(&mut self, stack: &mut Vec<Obj>, bit: u64) {
        self.tree_mark_to(stack, bit, &std::collections::HashSet::new());
    }

    /// `tree_mark`, with `leaves` marked and never traversed.
    pub(crate) fn tree_mark_to(
        &mut self,
        stack: &mut Vec<Obj>,
        bit: u64,
        leaves: &std::collections::HashSet<u64>,
    ) {
        while let Some(o) = stack.pop() {
            if o.is_nil() || !self.plausible(o.word().raw()) || self.flags_word(o) & bit != 0 {
                continue;
            }
            // Only a word run carrying the allocation magic is an object.
            // Writing a mark through anything else corrupts live data.
            if self.flags_word(o) & crate::objects::FLAG_MAGIC_BIT == 0 {
                continue;
            }
            self.set_bit(o, bit);
            if leaves.contains(&o.word().raw()) {
                continue;
            }

            // The type word is a reference like any other.
            let ty = self.type_of_word(o);
            if !ty.is_nil() {
                stack.push(ty);
            }

            // The kind field only: the mark bit, the meta bit, the meta count
            // and x-lang's attribute bits ride the same word.
            let flags = crate::objects::kind_load(self.flags_word(o));
            let n = self.data_len(o);
            match flags {
                // Both words are references.
                f if f == FLAG_PAIR || f == FLAG_SPAIR || f == FLAG_ITER => {
                    stack.push(self.data(o, 0).as_obj());
                    stack.push(self.data(o, 1).as_obj());
                }
                // A callable: slot 0 is a TABLE INDEX (raw, never traced);
                // slot 1 is the state — a spine for closures and operatives,
                // the combiner for a wrap — and the captured environment rides
                // the spine, traced like everything else on it.
                f if f == FLAG_FN || f == FLAG_OP || f == FLAG_WRAP => {
                    stack.push(self.data(o, 1).as_obj());
                }
                // THE FALSE SINGLETON IS SCRATCH SPACE. It looks like a value
                // with nothing in it, and x-lang hangs the include list off its
                // REST — lib/x/boot/module.x does that at boot and reads it for
                // the rest of the run. Its first word is its text, raw bytes
                // the trace must never read as an object.
                f if f == FLAG_FALSE => {
                    if self.extent_ok(o, n) {
                        for i in 1..n {
                            stack.push(self.data(o, i).as_obj());
                        }
                    }
                }
                // val mark (raw), the marks pair, the text, the RO flag (raw).
                // The MARKS pair is marked but its kind refuses traversal below
                // — its words are raw offsets, exactly the slots the reference's
                // buffer mark handler declines to walk.
                f if f == FLAG_BUF => {
                    stack.push(self.data(o, 1).as_obj());
                    stack.push(self.data(o, 2).as_obj());
                }
                // Raw marks: an object with NO object slots. Marked, never
                // traversed.
                f if f == FLAG_BUFMARKS => {}
                // A slot vector: the length object, never the addresses.
                f if f == crate::objects::FLAG_SLOTS => {
                    stack.push(self.data(o, 0).as_obj());
                }
                // Everything else: either a raw value (int, char, prim index,
                // foreign address, string byte offset) or an INSTANCE whose words
                // are x-lang's to use. The raw kinds have no references to miss;
                // the instances are traced conservatively.
                _ => {
                    // Bounded by the heap: a conservative reference can land
                    // on a word run whose fake "length" is an address — armed
                    // allocations put zero meta words before every header, so
                    // a misaligned hit reads flags 0 with a giant n, and an
                    // unclamped walk burns a minute inside one mark step.
                    if flags.raw() == 0 && self.extent_ok(o, n) {
                        for i in 0..n {
                            let w = self.data(o, i).raw();
                            if self.plausible(w) {
                                stack.push(Word(w).as_obj());
                            }
                        }
                    }
                }
            }
        }
    }
}

impl Objects {
    /// Reclaim every object not reachable from `roots`.
    ///
    /// Answers how many were freed. The chain is rebuilt as it is walked, so a
    /// swept object is off it before its words are handed out again.
    ///
    /// The kept objects stay in chain order, newest first, as the reference's
    /// sweep unlinks in place: everything past an object on the chain is older
    /// than it. The image writer walks the chain from a cursor on that promise
    /// (x-lang tools/dev/image-write.x).
    pub fn sweep(&mut self) -> usize {
        let mut freed = 0usize;
        let mut head = crate::obj::NIL;
        let mut tail = crate::obj::NIL;
        let mut at = self.heap_chain;
        while !at.is_nil() {
            let next = self.chain_next(at);
            if self.is_marked(at) {
                self.clear_mark(at);
                if tail.is_nil() {
                    head = at;
                } else {
                    self.set_chain_next(tail, at);
                }
                tail = at;
            } else {
                // NON-MOVING: the words stay where they are and go back on a
                // free list for an allocation of exactly this size. Nothing is
                // compacted, so every address x-lang is holding stays valid.
                let n = self.data_len(at);
                let meta = (self.flags_word(at) >> crate::objects::FLAG_META_SHIFT) & 0x3f;
                // An object that owns its first datum's run gives it back, as
                // the reference's x_obj_free frees it.
                if self.flags_word(at) & crate::objects::ATTR_OWN != 0 {
                    let run = self.data(at, 0).as_addr();
                    self.heap.free_bytes(run);
                }
                if self.poison_freed {
                    let was = self.flags_word(at) & !MARK;
                    // Keep the first two data words as well: when the trap
                    // fires, WHAT the lost object held identifies it far faster
                    // than its address does.
                    let d0 = if n > 0 { self.data(at, 0).raw() } else { 0 };
                    let d1 = if n > 1 { self.data(at, 1).raw() } else { 0 };
                    self.freed_kind.insert(at, (was, d0, d1));
                    self.set_flags_word(at, POISON);
                } else {
                    self.set_flags_word(at, FREED);
                }
                // The free list is threaded through the freed object's own
                // heap link word, which nothing reads once it is off the chain.
                let rest = std::mem::replace(
                    self.free.entry((n << 8) | meta).or_insert(crate::obj::NIL),
                    at,
                );
                self.set_chain_next(at, rest);
                freed += 1;
            }
            at = next;
        }
        if !tail.is_nil() {
            self.set_chain_next(tail, crate::obj::NIL);
        }
        self.heap_chain = head;
        self.live -= freed;
        self.count_allocs(-(freed as i64));
        freed
    }

    /// Take a free object of exactly `n` data words and `meta` meta words, if
    /// one is waiting.
    pub(crate) fn take_free(&mut self, n: usize, meta: usize) -> Option<Obj> {
        // While poisoning, nothing is handed back: reuse overwrites the poison,
        // which is exactly what hides the bug being hunted.
        if self.poison_freed {
            return None;
        }
        let key = ((n as u64) << 8) | meta as u64;
        let o = *self.free.get(&key)?;
        if o.is_nil() {
            return None;
        }
        let rest = self.chain_next(o);
        self.free.insert(key, rest);
        Some(o)
    }

    /// The objects on one size's free list, newest first.
    pub(crate) fn free_list(&self, mut at: Obj) -> Vec<Obj> {
        let mut out = Vec::new();
        while !at.is_nil() {
            out.push(at);
            at = self.chain_next(at);
        }
        out
    }

    /// How many objects are on the free list.
    pub fn free_count(&self) -> usize {
        self.free.values().map(|&o| self.free_list(o).len()).sum()
    }
}

impl crate::engine::Engine {
    /// Everything a collection must start from.
    ///
    /// The awkward ones are the evaluator's own. A form being evaluated lives in
    /// a Rust local and in nothing else — it came from the reader and no object
    /// points at it — so without `roots` a collection during its evaluation
    /// would free the code that is running. `gc/explicit-only` narrows when that
    /// can happen; it does not remove it, because x-lang can call
    /// `(heap collect)` from anywhere.
    fn root_set(&self) -> Vec<Obj> {
        // The root set. Anything reachable from the base needs no entry here:
        // %token-eof and %sigint-flag are bound in every base's env, the
        // catalogue is base slot 0, and #f is the base's FALSE slot. What is
        // listed is engine-held state with no path from the base:
        //
        //   spair/satom markers   sentinels the reference keeps as C statics;
        //                         nothing on the type references them.
        //   symbol tables         per-base interning, engine-held as the
        //                         reference's are; an interned-but-unbound
        //                         symbol has no other reference.
        //   roots / env_roots /   the evaluator's Rust locals, pushed and
        //   base_stack / tail       truncated as evaluation proceeds.
        //   reader texts          the source being read.
        let mut r: Vec<Obj> = vec![
            self.base,
            self.objects.spair_marker,
            self.objects.satom_marker,
            self.objects.pair_type,
        ];
        r.push(self.objects.int_read);
        r.push(self.objects.builtin_syntax);
        r.extend(self.objects.kind_handles.iter().copied());
        r.extend(self.objects.other_kind_handles.values().copied());
        r.extend(self.objects.int_states.iter().copied());
        r.extend(self.objects.eval_handlers.iter().copied());
        r.push(self.objects.callable_call_handler);
        r.push(self.objects.list_call_handler);
        r.push(self.objects.str_call_handler);

        r.extend(self.objects.interned());
        for (name, obj) in &self.prim_bindings {
            r.push(*name);
            r.push(*obj);
        }
        for syms in self.base_syms.values() {
            r.extend(syms.all());
        }

        // The evaluator's live values.
        r.extend(self.base_stack.iter().copied());
        r.extend(self.roots.iter().copied());
        r.extend(self.foreign_spines.iter().copied());
        r.extend(self.call_cells.iter().map(|c| c.0));
        r.extend(self.call_cells.iter().map(|c| c.1));

        // The library's OWN roots — `heap mark-root!`. Named explicitly, as
        // the reference's third mark pass names them, so the guarantee the
        // instruction promises does not depend on the list also being
        // reachable through the base.
        let roots_list = crate::base::get(&self.objects, self.base, crate::base::MARK_ROOTS);
        r.extend(self.objects.list(roots_list));
        r
    }

    /// The environments the engine is holding directly.
    ///
    /// A frame the evaluator is running in is named by a Rust local and nothing
    /// else — the same problem the object roots have, with the same answer.
    fn env_root_set(&self) -> Vec<EnvId> {
        let mut e: Vec<EnvId> = vec![crate::base::env_of(&self.objects, self.base)];
        // The parked tail's environment and the save/guard chains ride the
        // base's own rows, reachable through the base root; the tco-env row
        // still holds a HOLDER the frame walk must expand from.
        let tco_env = crate::base::get(&self.objects, self.base, crate::base::TCO_ENV);
        if !tco_env.is_nil() {
            e.push(EnvId::from_obj(tco_env));
        }
        e.extend(self.env_roots.iter().copied());
        e
    }

    /// `(heap collect)` — reclaim what nothing can reach. Answers the count.
    ///
    /// The mark phase, then the sweep phase, each called through its slot in
    /// the base's slot vector, as the reference's collect calls them: a
    /// language that stores a routine in either slot is called in its place.
    pub fn collect(&mut self) -> usize {
        self.last_freed = 0;
        let mut none: [u64; 0] = [];
        let _ = self.slot_call(crate::slots::HEAP_MARK, &mut none);
        let _ = self.slot_call(crate::slots::HEAP_SWEEP, &mut none);
        self.in_gc = false;
        self.last_freed
    }

    /// The collector's mark phase: the mark hooks, then everything reachable
    /// from the roots. The reference's `x_heap_mark_phase`.
    pub(crate) fn mark_phase(&mut self) {
        // HOOKS FIRST, BEFORE ANY MARKING.
        if !self.in_gc {
            self.in_gc = true;
            self.run_gc_hooks(crate::base::MARK_HOOKS);
        }

        let mut ostack = self.root_set();
        for e in self.env_root_set() {
            ostack.push(e.obj());
        }
        let bases: Vec<Obj> = std::iter::once(self.base)
            .chain(self.base_stack.iter().copied())
            .collect();
        for b in bases {
            self.objects.root_chain_into(b, &mut ostack);
        }
        // The control records and continuation snapshots hold spines, names
        // and values nothing else points at while an evaluation is captured.
        let push_rec = |ostack: &mut Vec<Obj>, r: &crate::eval::ControlRec| match r {
            crate::eval::ControlRec::Body { rest, env, .. } => {
                ostack.push(*rest);
                ostack.push(env.obj());
            }
            crate::eval::ControlRec::Args {
                callee,
                done,
                rest,
                env,
                ..
            } => {
                ostack.push(*callee);
                ostack.extend(done.iter().copied());
                ostack.push(*rest);
                ostack.push(env.obj());
            }
            crate::eval::ControlRec::Bind { name, env, .. } => {
                ostack.push(*name);
                ostack.push(env.obj());
            }
            crate::eval::ControlRec::Pass { .. } => {}
        };
        for r in &self.control {
            push_rec(&mut ostack, &r.rec);
        }
        for snap in self.cont_snapshots.values() {
            for r in &snap.recs {
                push_rec(&mut ostack, &r.rec);
            }
        }
        self.objects.mark(&mut ostack);
    }

    /// The collector's sweep phase: the free hooks, then the sweep. The
    /// reference's `x_heap_sweep_phase`.
    pub(crate) fn sweep_phase(&mut self) {
        self.run_gc_hooks(crate::base::FREE_HOOKS);

        let freed = self.objects.sweep();
        self.last_freed += freed;

        // A snapshot outlives its continuation OBJECT only as garbage: when
        // the sweep frees the cont, its snapshot goes too — the same
        // freed-flag purge the frame index uses.
        self.cont_snapshots.retain(|_, snap| {
            let w = self.objects.flags_word(snap.k);
            w != crate::collect::FREED && w != crate::collect::POISON
        });

        // Rust-side maps keyed by heap ADDRESS outlive what they describe: an
        // address outlives its object, and a recycled chunk at the same
        // address would inherit the dead object's entry. The frame index
        // would hand a new holder the dead frame's map; `base_syms` would
        // hand a new base the dead base's interned symbols — aliased symbol
        // identities, which no heap-side check can see. Purge here, before
        // the mutator can allocate into the freed chunks. Sweep stamps every
        // freed chunk's flags word, so the test is one read per map key —
        // never a walk of the free list, whose size is unbounded.
        let o = &self.objects;
        self.base_syms.retain(|b, _| !o.is_freed(*b));

        // DEBUG (X_DBG_FREECHECK): nothing REACHABLE may sit on the free
        // list. A missing root frees a live object; under reuse its chunk
        // serves two owners and the corruption surfaces arbitrarily far away.
        #[cfg(debug_assertions)]
        if std::env::var("X_DBG_FREECHECK").is_ok() {
            let mut stack = self.root_set();
            for e in self.env_root_set() {
                stack.push(e.obj());
            }
            self.objects.mark(&mut stack);
            let mut victims = Vec::new();
            for &head in self.objects.free.values() {
                for o in self.objects.free_list(head) {
                    if self.objects.is_marked(o) {
                        victims.push(o);
                    }
                }
            }
            for &v in victims.iter().take(5) {
                eprintln!(
                    "FREECHECK: freed-but-REACHABLE {} held by {:?}",
                    self.objects.describe_word(v.word().raw()),
                    self.objects.holders_of(v)
                );
            }
            let mut at = self.objects.heap_chain;
            while !at.is_nil() {
                self.objects.clear_mark(at);
                at = self.objects.chain_next(at);
            }
            if !victims.is_empty() {
                panic!(
                    "FREECHECK: {} reachable objects on the free list",
                    victims.len()
                );
            }
        }
    }

    /// Invoke every callable on one of the base's handler lists, with NO
    /// arguments — one call per hook per collection, as `x_heap_run_hooks`
    /// does. A raising hook does not abort the collection. The engine is the
    /// consuming layer: registration without invocation would satisfy any
    /// check that only asks whether a handler survives.
    fn run_gc_hooks(&mut self, slot: usize) {
        let list = crate::base::get(&self.objects, self.base, slot);
        if list.is_nil() {
            return;
        }
        let hooks: Vec<Obj> = self.objects.list(list).collect();
        let env = self.root_env();
        for h in hooks {
            // A raising hook must not abort the collection.
            // A raising hook must not abort the collection.
            let _ = self.call_with_values(h, &[], env);
        }
    }

    /// Hold `o` live across anything that might collect.
    pub(crate) fn root_push(&mut self, o: Obj) {
        self.roots.push(o);
    }

    pub(crate) fn root_truncate(&mut self, to: usize) {
        self.roots.truncate(to);
    }

    pub(crate) fn root_mark(&self) -> usize {
        self.roots.len()
    }

    /// Hold a FRAME live across anything that might collect.
    pub(crate) fn env_root_push(&mut self, e: EnvId) {
        self.env_roots.push(e);
    }

    pub(crate) fn env_root_truncate(&mut self, to: usize) {
        self.env_roots.truncate(to);
    }

    pub(crate) fn env_root_mark(&self) -> usize {
        self.env_roots.len()
    }
}

#[cfg(test)]
mod tests {

    use crate::engine::Engine;

    /// A call's frame is gone once the call returns: an activation that
    /// captured nothing has no reason to outlive the call.
    #[test]
    fn a_returned_call_leaves_no_frame_behind() {
        // Frames are heap objects, so "no frame survives a returned call"
        // means the LIVE COUNT returns to its settled level — the holders and
        // their chains are ordinary garbage.
        let mut e = Engine::new();
        e.eval_str("(def f (fn (self n) (+ n 1)))").unwrap();
        // One round settles whatever the first evaluation interns; an
        // IDENTICAL second round must leave the live count exactly where it
        // was. Any per-call leak — a holder, a chain cell, a binding — shows
        // as growth here.
        e.eval_str("(f 1) (f 2) (f 3)").unwrap();
        e.collect();
        let settled = e.objects.live;

        e.eval_str("(f 1) (f 2) (f 3)").unwrap();
        e.collect();
        assert_eq!(e.objects.live, settled);
    }

    /// A CAPTURED frame is not: the closure `g` returns holds the frame that
    /// binds `n`, and reclaiming it would unbind a name that is still in scope.
    #[test]
    fn a_captured_frame_survives() {
        let mut e = Engine::new();
        e.eval_str("(def g (fn (self n) (fn (self2) n)))").unwrap();
        e.eval_str("(def held (g 42))").unwrap();
        e.collect();
        let v = e.eval_str("(held)").unwrap();
        assert_eq!(e.objects.as_int(v), 42);
    }

    /// A tree mark sets the caller's bit on what it reaches, and the chain
    /// clear takes it off everything on the chain, an object no root holds
    /// included -- x-engine-c's x_heap_tree_mark and x_heap_chain_clear.
    #[test]
    fn a_tree_mark_sets_the_callers_bit_and_a_chain_clear_takes_it_back() {
        const BIT: u64 = 0x400;
        let mut e = Engine::new();
        let inner = e.eval_str("(pair 1 2)").unwrap();
        let outer = e.objects.pair(inner, crate::obj::NIL);
        e.objects.tree_mark(&mut vec![outer], BIT);
        assert_ne!(e.objects.flags_word(outer) & BIT, 0);
        assert_ne!(e.objects.flags_word(inner) & BIT, 0);
        e.objects.chain_clear(BIT);
        assert_eq!(e.objects.flags_word(outer) & BIT, 0);
        assert_eq!(e.objects.flags_word(inner) & BIT, 0);
    }

    /// And so is its PARENT chain, which is what a lookup walks. `outer` is not
    /// named by the closure directly — only by the frame the closure captured.
    #[test]
    fn the_parent_of_a_captured_frame_survives() {
        let mut e = Engine::new();
        e.eval_str("(def h (fn (self outer) ((fn (self2 inner) (fn (self3) outer)) 0)))")
            .unwrap();
        e.eval_str("(def held (h 7))").unwrap();
        e.collect();
        let v = e.eval_str("(held)").unwrap();
        assert_eq!(e.objects.as_int(v), 7);
    }

    /// Every object a sweep frees is handed back once, and only once, before
    /// its size's list runs dry.
    #[test]
    fn a_swept_object_is_handed_back_once() {
        let mut e = Engine::new();
        e.eval_str("(def f (fn (self n) (+ n 1))) (f 1) (f 2) (f 3)")
            .unwrap();
        e.collect();
        let before = e.objects.free_count();
        assert!(before > 0);
        let keys: Vec<u64> = e.objects.free.keys().copied().collect();
        let mut seen = std::collections::HashSet::new();
        for k in keys {
            let (n, meta) = ((k >> 8) as usize, (k & 0xff) as usize);
            while let Some(o) = e.objects.take_free(n, meta) {
                assert!(e.objects.is_freed(o));
                assert!(seen.insert(o.word().raw()));
            }
        }
        assert_eq!(seen.len(), before);
        assert_eq!(e.objects.free_count(), 0);
    }

    /// A process that calls forever must not grow forever: the LIVE COUNT
    /// stays flat across identical call-and-collect rounds.
    #[test]
    fn repeated_calls_hold_the_live_count_flat() {
        let mut e = Engine::new();
        e.eval_str("(def f (fn (self n) (+ n 1)))").unwrap();
        e.eval_str("(f 1)").unwrap();
        e.collect();
        let settled = e.objects.live;
        for _ in 0..10 {
            e.eval_str("(f 1)").unwrap();
            e.collect();
        }
        assert_eq!(e.objects.live, settled);
    }
}
