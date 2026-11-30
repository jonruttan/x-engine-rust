//! The symbol table.
//!
//! Name to object, and nothing else. It is a separate part because interning is
//! a POLICY over object construction rather than a property of storage: the
//! objects can make a symbol object any time, and this decides that it should make
//! at most one per spelling.
//!
//! x-lang requires that policy. `eq?` on two spellings of one name must hold, so
//! symbol identity IS pointer identity, and `str ->sym` answering a fresh object
//! would compare false against the same name written as a literal while every
//! other test still passed.
//!
//! PER BASE, as the reference interns. The engine's own base also answers
//! from the shared table, which holds the instruction names; a base `base make`
//! makes interns every name in its own table, so each of its symbols carries
//! its own types. A symbol another base interned is looked up as this base's
//! own symbol of its spelling (`Envs::lookup_entry`), as `x_env_own_symbol`
//! does, which is what lets a form the host read run in a child.

use crate::obj::Obj;
use std::collections::HashMap;

pub struct Symbols {
    table: HashMap<String, Obj>,
    /// Every name is interned here, the shared table never consulted: the
    /// table of a base `base make` made.
    own_all: bool,
}

impl Symbols {
    /// Every interned symbol — all of them are roots.
    pub fn all(&self) -> Vec<Obj> {
        self.table.values().copied().collect()
    }

    /// The engine's own base's table, which answers an instruction name from
    /// the shared table.
    pub fn new() -> Self {
        Symbols {
            table: HashMap::new(),
            own_all: false,
        }
    }

    /// A made base's table: every name interned in it.
    pub fn for_base() -> Self {
        Symbols {
            table: HashMap::new(),
            own_all: true,
        }
    }

    /// Whether this table interns every name itself.
    pub fn own_all(&self) -> bool {
        self.own_all
    }

    /// The object already interned under this name, if any.
    pub fn get(&self, name: &str) -> Option<Obj> {
        self.table.get(name).copied()
    }

    /// Record the object for this name. The caller constructs it, because
    /// constructing objects is the objects's job, not this table's.
    pub fn put(&mut self, name: &str, o: Obj) {
        self.table.insert(name.to_string(), o);
    }
}

/// A made base's table: a base with no table yet is one `base make` made.
impl Default for Symbols {
    fn default() -> Self {
        Self::for_base()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obj::NIL;

    #[test]
    fn a_name_is_absent_until_it_is_put() {
        let mut s = Symbols::new();
        assert!(s.get("alpha").is_none());
        s.put("alpha", NIL);
        assert_eq!(s.get("alpha"), Some(NIL));
    }

    /// Distinct spellings are distinct entries; the table does not conflate.
    #[test]
    fn distinct_names_do_not_collide() {
        let mut s = Symbols::new();
        let alpha = crate::obj::Word(8).as_obj();
        s.put("alpha", alpha);
        assert_eq!(s.get("alpha"), Some(alpha));
        assert!(s.get("beta").is_none());
    }
}
