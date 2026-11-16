//! The scan result: a compact arena tree.
//!
//! Every file and folder is one fixed-size [`Node`] (56 bytes) in a single
//! vector; names live back to back in one byte buffer and extensions are
//! interned, so a drive with several million files needs no per-node heap
//! allocation. Node 0 is a virtual root; each scanned drive or folder is one
//! of its children (flag [`flags::ROOT`]) whose name is the full path.
//!
//! Invariant: a node's parent always has a smaller index than the node. This
//! makes [`Tree::aggregate`] a single reverse pass.

use crate::filetypes::{self, Category};
use std::collections::HashMap;

pub type NodeId = u32;

/// "No node": end of a sibling list, or no children.
pub const NONE: NodeId = u32::MAX;
/// The virtual root that holds all scan roots.
pub const ROOT: NodeId = 0;

pub mod flags {
    /// A folder.
    pub const DIR: u16 = 1 << 0;
    /// A junction, symbolic link or other reparse point. Never followed.
    pub const REPARSE: u16 = 1 << 1;
    /// An additional name of a file that was already counted (size 0 here).
    pub const HARDLINK: u16 = 1 << 2;
    /// NTFS-compressed.
    pub const COMPRESSED: u16 = 1 << 3;
    /// Sparse file.
    pub const SPARSE: u16 = 1 << 4;
    /// A folder that could not be opened (access denied or another error).
    pub const DENIED: u16 = 1 << 5;
    /// Removed from the tree (deleted or replaced). Skip it everywhere.
    pub const DEAD: u16 = 1 << 6;
    pub const HIDDEN: u16 = 1 << 7;
    pub const SYSTEM: u16 = 1 << 8;
    /// A scan root: its name is a full path such as `C:\` or `D:\Projects`.
    pub const ROOT: u16 = 1 << 9;
    /// A cloud placeholder whose data is not on this disk.
    pub const OFFLINE: u16 = 1 << 10;
}

/// One file or folder. For folders `size`, `alloc`, `files`, `dirs` and
/// `mtime` describe everything below them once [`Tree::aggregate`] has run.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct Node {
    /// Logical size in bytes.
    pub size: u64,
    /// Size on disk in bytes.
    pub alloc: u64,
    /// Last modified, Unix seconds (for folders: the newest item inside).
    pub mtime: i64,
    pub parent: NodeId,
    pub first_child: NodeId,
    pub next_sibling: NodeId,
    name_off: u32,
    /// Files below this folder (1 for a file, 0 for an extra hard link name).
    pub files: u32,
    /// Folders below this folder.
    pub dirs: u32,
    name_len: u16,
    /// Interned extension, see [`Tree::ext_name`]. 0 = none.
    pub ext: u16,
    /// Interned owner, see [`Tree::owner_name`]. 0 = unknown.
    pub owner: u16,
    pub flags: u16,
}

impl Node {
    #[inline]
    pub fn is_dir(&self) -> bool {
        self.flags & flags::DIR != 0
    }
    #[inline]
    pub fn is_dead(&self) -> bool {
        self.flags & flags::DEAD != 0
    }
    #[inline]
    pub fn has(&self, flag: u16) -> bool {
        self.flags & flag != 0
    }
    /// A regular file entry (not a folder), including extra hard link names.
    #[inline]
    pub fn is_file(&self) -> bool {
        self.flags & flags::DIR == 0
    }
}

#[derive(Clone, Debug)]
pub struct Tree {
    nodes: Vec<Node>,
    names: Vec<u8>,
    exts: Vec<Box<str>>,
    ext_cat: Vec<Category>,
    ext_map: HashMap<Box<str>, u16>,
    owners: Vec<Box<str>>,
    owner_map: HashMap<Box<str>, u16>,
    generation: u64,
    dead: usize,
}

impl Default for Tree {
    fn default() -> Self {
        Self::new()
    }
}

/// Iterator over the live children of a node.
pub struct Children<'a> {
    tree: &'a Tree,
    next: NodeId,
}

impl Iterator for Children<'_> {
    type Item = NodeId;
    #[inline]
    fn next(&mut self) -> Option<NodeId> {
        if self.next == NONE {
            return None;
        }
        let id = self.next;
        self.next = self.tree.nodes[id as usize].next_sibling;
        Some(id)
    }
}

impl Tree {
    /// An empty tree with just the virtual root.
    pub fn new() -> Self {
        Self::with_capacity(0)
    }

    pub fn with_capacity(nodes: usize) -> Self {
        let mut t = Tree {
            nodes: Vec::with_capacity(nodes + 1),
            names: Vec::with_capacity(nodes * 16),
            exts: vec!["".into()],
            ext_cat: vec![Category::Other],
            ext_map: HashMap::new(),
            owners: vec!["".into()],
            owner_map: HashMap::new(),
            generation: 0,
            dead: 0,
        };
        t.nodes.push(Node {
            size: 0,
            alloc: 0,
            mtime: 0,
            parent: NONE,
            first_child: NONE,
            next_sibling: NONE,
            name_off: 0,
            files: 0,
            dirs: 0,
            name_len: 0,
            ext: 0,
            owner: 0,
            flags: flags::DIR,
        });
        t
    }

    // ------------------------------------------------------------------ reading

    /// Number of nodes ever added, including the virtual root and dead nodes.
    #[inline]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes[0].first_child == NONE
    }

    #[inline]
    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id as usize]
    }

    /// All nodes, for fast linear passes. Index = [`NodeId`]. Check
    /// [`Node::is_dead`]; index 0 is the virtual root.
    #[inline]
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// Is this id inside the tree and not removed?
    pub fn is_live(&self, id: NodeId) -> bool {
        (id as usize) < self.nodes.len() && !self.nodes[id as usize].is_dead()
    }

    #[inline]
    pub fn name(&self, id: NodeId) -> &str {
        let n = &self.nodes[id as usize];
        let bytes = &self.names[n.name_off as usize..n.name_off as usize + n.name_len as usize];
        // Only whole `&str`s are ever appended to `names`.
        unsafe { std::str::from_utf8_unchecked(bytes) }
    }

    #[inline]
    pub fn children(&self, id: NodeId) -> Children<'_> {
        Children {
            tree: self,
            next: self.nodes[id as usize].first_child,
        }
    }

    pub fn child_count(&self, id: NodeId) -> usize {
        self.children(id).count()
    }

    /// The scan roots (children of the virtual root).
    pub fn roots(&self) -> Vec<NodeId> {
        let mut v: Vec<NodeId> = self.children(ROOT).collect();
        v.reverse();
        v
    }

    /// Full path of a node, e.g. `C:\Users\Public\file.txt`. Empty for the virtual root.
    pub fn path(&self, id: NodeId) -> String {
        let mut chain = Vec::new();
        let mut cur = id;
        while cur != NONE && cur != ROOT {
            chain.push(cur);
            cur = self.nodes[cur as usize].parent;
        }
        let mut out = String::new();
        for &n in chain.iter().rev() {
            if !out.is_empty() && !out.ends_with('\\') {
                out.push('\\');
            }
            out.push_str(self.name(n));
        }
        out
    }

    /// The scan root a node belongs to (itself if it is one).
    pub fn root_of(&self, id: NodeId) -> NodeId {
        let mut cur = id;
        while cur != ROOT && cur != NONE {
            let p = self.nodes[cur as usize].parent;
            if p == ROOT {
                return cur;
            }
            cur = p;
        }
        ROOT
    }

    /// Distance from the virtual root (scan roots are at depth 1).
    pub fn depth(&self, id: NodeId) -> u32 {
        let mut d = 0;
        let mut cur = id;
        while cur != ROOT && cur != NONE {
            cur = self.nodes[cur as usize].parent;
            d += 1;
        }
        d
    }

    /// Is `id` equal to `ancestor` or somewhere below it?
    pub fn is_within(&self, id: NodeId, ancestor: NodeId) -> bool {
        let mut cur = id;
        while cur != NONE {
            if cur == ancestor {
                return true;
            }
            cur = self.nodes[cur as usize].parent;
        }
        false
    }

    /// Calls `f` for `root` and every live node below it (depth first, parents first).
    pub fn walk(&self, root: NodeId, mut f: impl FnMut(NodeId, &Node)) {
        if !self.is_live(root) {
            return;
        }
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let n = &self.nodes[id as usize];
            f(id, n);
            let mut c = n.first_child;
            while c != NONE {
                stack.push(c);
                c = self.nodes[c as usize].next_sibling;
            }
        }
    }

    /// Extension text (lower case, without the dot) for an interned id. `""` for 0.
    #[inline]
    pub fn ext_name(&self, ext: u16) -> &str {
        self.exts.get(ext as usize).map(|s| &**s).unwrap_or("")
    }

    /// The id of an extension if any file in the tree has it.
    pub fn ext_id(&self, ext: &str) -> Option<u16> {
        if ext.is_empty() {
            return Some(0);
        }
        self.ext_map.get(ext.to_lowercase().as_str()).copied()
    }

    /// How many distinct extensions are interned (ids `0..ext_count()`).
    pub fn ext_count(&self) -> usize {
        self.exts.len()
    }

    #[inline]
    pub fn ext_category(&self, ext: u16) -> Category {
        self.ext_cat
            .get(ext as usize)
            .copied()
            .unwrap_or(Category::Other)
    }

    /// File-type category of a node (folders are [`Category::Other`]).
    #[inline]
    pub fn category(&self, id: NodeId) -> Category {
        self.ext_category(self.nodes[id as usize].ext)
    }

    #[inline]
    pub fn owner_name(&self, owner: u16) -> &str {
        self.owners.get(owner as usize).map(|s| &**s).unwrap_or("")
    }

    /// How many distinct owners are interned (ids `0..owner_count()`, 0 = unknown).
    pub fn owner_count(&self) -> usize {
        self.owners.len()
    }

    /// Changes whenever the tree is modified; views use it to drop caches.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// How many nodes are dead (removed but still occupying their slot).
    pub fn dead_count(&self) -> usize {
        self.dead
    }

    /// A copy without the dead nodes. All ids change; the order (and with it
    /// the parent-before-child invariant) is kept.
    pub fn compact(&self) -> Tree {
        let mut out = Tree::with_capacity(self.nodes.len() - self.dead);
        out.exts = self.exts.clone();
        out.ext_cat = self.ext_cat.clone();
        out.ext_map = self.ext_map.clone();
        out.owners = self.owners.clone();
        out.owner_map = self.owner_map.clone();
        out.generation = self.generation + 1;
        out.nodes.clear();
        let mut remap = vec![NONE; self.nodes.len()];
        let mut next = 0u32;
        for (i, n) in self.nodes.iter().enumerate() {
            if !n.is_dead() {
                remap[i] = next;
                next += 1;
            }
        }
        let map = |x: NodeId| if x == NONE { NONE } else { remap[x as usize] };
        for n in self.nodes.iter().filter(|n| !n.is_dead()) {
            let mut m = *n;
            m.parent = map(n.parent);
            m.first_child = map(n.first_child);
            m.next_sibling = map(n.next_sibling);
            m.name_off = out.names.len() as u32;
            let start = n.name_off as usize;
            out.names
                .extend_from_slice(&self.names[start..start + n.name_len as usize]);
            out.nodes.push(m);
        }
        out
    }

    /// Makes sure [`Tree::generation`] is larger than `seen`, so that caches
    /// built for another tree with that generation are dropped when this
    /// tree takes its place.
    pub fn ensure_generation_above(&mut self, seen: u64) {
        if self.generation <= seen {
            self.generation = seen + 1;
        }
    }

    /// Gives back the spare capacity left over from growing while scanning.
    pub fn shrink_to_fit(&mut self) {
        self.nodes.shrink_to_fit();
        self.names.shrink_to_fit();
    }

    /// Approximate heap use in bytes.
    pub fn memory_bytes(&self) -> usize {
        self.nodes.capacity() * std::mem::size_of::<Node>()
            + self.names.capacity()
            + self.exts.iter().map(|e| e.len() + 40).sum::<usize>()
    }

    // ----------------------------------------------------------------- building

    fn intern_ext(&mut self, name: &str) -> u16 {
        match extension_of(name) {
            Some(ext) => self.intern_ext_raw(ext),
            None => 0,
        }
    }

    /// Interns an extension in any letter case (at most 12 bytes).
    fn intern_ext_raw(&mut self, ext: &str) -> u16 {
        if ext.is_ascii() {
            let mut buf = [0u8; 12];
            let b = &mut buf[..ext.len()];
            b.copy_from_slice(ext.as_bytes());
            b.make_ascii_lowercase();
            // ASCII in, ASCII out.
            let lower = unsafe { std::str::from_utf8_unchecked(b) };
            if let Some(&id) = self.ext_map.get(lower) {
                return id;
            }
            let owned = lower.to_string();
            self.intern_ext_str(&owned)
        } else {
            let owned = ext.to_lowercase();
            self.intern_ext_str(&owned)
        }
    }

    fn intern_ext_str(&mut self, lower: &str) -> u16 {
        if let Some(&id) = self.ext_map.get(lower) {
            return id;
        }
        if self.exts.len() >= u16::MAX as usize {
            return 0;
        }
        let id = self.exts.len() as u16;
        self.exts.push(lower.into());
        self.ext_cat.push(filetypes::category_of(lower));
        self.ext_map.insert(lower.into(), id);
        id
    }

    /// Interns an owner name (e.g. `DESKTOP\alex`) and returns its id.
    pub fn intern_owner(&mut self, owner: &str) -> u16 {
        if owner.is_empty() {
            return 0;
        }
        if let Some(&id) = self.owner_map.get(owner) {
            return id;
        }
        if self.owners.len() >= u16::MAX as usize {
            return 0;
        }
        let id = self.owners.len() as u16;
        self.owners.push(owner.into());
        self.owner_map.insert(owner.into(), id);
        id
    }

    pub fn set_owner(&mut self, id: NodeId, owner: u16) {
        self.nodes[id as usize].owner = owner;
    }

    #[allow(clippy::too_many_arguments)]
    fn push_node(
        &mut self,
        parent: NodeId,
        name_off: usize,
        name_len: usize,
        ext: u16,
        flags: u16,
        size: u64,
        alloc: u64,
        mtime: i64,
    ) -> NodeId {
        assert!(
            (parent as usize) < self.nodes.len(),
            "parent must be added before its children"
        );
        assert!(self.nodes.len() < NONE as usize - 1, "too many nodes");
        let id = self.nodes.len() as NodeId;
        let is_dir = flags & flags::DIR != 0;
        let is_link = flags & flags::HARDLINK != 0;
        let next = self.nodes[parent as usize].first_child;
        self.nodes.push(Node {
            size: if is_dir || is_link { 0 } else { size },
            alloc: if is_dir || is_link { 0 } else { alloc },
            mtime,
            parent,
            first_child: NONE,
            next_sibling: next,
            name_off: name_off as u32,
            files: if is_dir || is_link { 0 } else { 1 },
            dirs: 0,
            name_len: name_len as u16,
            ext,
            owner: 0,
            flags,
        });
        self.nodes[parent as usize].first_child = id;
        id
    }

    /// Adds a file or folder below `parent` and returns its id. Folder totals
    /// are not updated: call [`Tree::aggregate`] once the scan is complete.
    /// `size` and `alloc` are ignored for folders and for `HARDLINK` entries.
    pub fn add(
        &mut self,
        parent: NodeId,
        name: &str,
        flags: u16,
        size: u64,
        alloc: u64,
        mtime: i64,
    ) -> NodeId {
        let name = if name.len() > u16::MAX as usize {
            let mut end = u16::MAX as usize;
            while !name.is_char_boundary(end) {
                end -= 1;
            }
            &name[..end]
        } else {
            name
        };
        let ext = if flags & flags::DIR == 0 {
            self.intern_ext(name)
        } else {
            0
        };
        let off = self.names.len();
        assert!(off + name.len() < u32::MAX as usize, "name buffer full");
        self.names.extend_from_slice(name.as_bytes());
        self.push_node(parent, off, name.len(), ext, flags, size, alloc, mtime)
    }

    /// Like [`Tree::add`] for a UTF-16 name as Windows returns it (unpaired
    /// surrogates become U+FFFD). Avoids a temporary `String`.
    pub fn add_utf16(
        &mut self,
        parent: NodeId,
        name: &[u16],
        flags: u16,
        size: u64,
        alloc: u64,
        mtime: i64,
    ) -> NodeId {
        let off = self.names.len();
        let mut buf = [0u8; 4];
        for c in char::decode_utf16(name.iter().copied()) {
            let c = c.unwrap_or(char::REPLACEMENT_CHARACTER);
            self.names
                .extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        }
        let len = self.names.len() - off;
        assert!(len <= u16::MAX as usize && self.names.len() < u32::MAX as usize);
        let ext = if flags & flags::DIR == 0 {
            let name = unsafe { std::str::from_utf8_unchecked(&self.names[off..]) };
            match extension_of(name) {
                Some(e) => {
                    // Copy it out (at most 12 bytes) so `self` can be borrowed mutably.
                    let mut buf = [0u8; 12];
                    let n = e.len();
                    buf[..n].copy_from_slice(e.as_bytes());
                    let e = unsafe { std::str::from_utf8_unchecked(&buf[..n]) };
                    self.intern_ext_raw(e)
                }
                None => 0,
            }
        } else {
            0
        };
        self.push_node(parent, off, len, ext, flags, size, alloc, mtime)
    }

    /// Adds a scan root below the virtual root. `path` is the full path
    /// (`C:\`, `D:\Projects`, `\\server\share\dir`).
    pub fn add_root(&mut self, path: &str, extra_flags: u16) -> NodeId {
        self.add(ROOT, path, flags::DIR | flags::ROOT | extra_flags, 0, 0, 0)
    }

    pub fn set_flag(&mut self, id: NodeId, flag: u16) {
        self.nodes[id as usize].flags |= flag;
    }

    /// Turns an already added file into "one more name of a file counted
    /// elsewhere": its size, size on disk and file count become 0. Call
    /// before [`Tree::aggregate`].
    pub fn mark_hardlink(&mut self, id: NodeId) {
        let n = &mut self.nodes[id as usize];
        if !n.is_dir() {
            n.flags |= flags::HARDLINK;
            n.size = 0;
            n.alloc = 0;
            n.files = 0;
        }
    }

    pub fn set_mtime(&mut self, id: NodeId, mtime: i64) {
        self.nodes[id as usize].mtime = mtime;
    }

    /// Recomputes every folder's totals from its files. One reverse pass.
    pub fn aggregate(&mut self) {
        for n in self.nodes.iter_mut() {
            if n.is_dir() {
                n.size = 0;
                n.alloc = 0;
                n.files = 0;
                n.dirs = 0;
            }
        }
        for i in (1..self.nodes.len()).rev() {
            let n = self.nodes[i];
            if n.is_dead() {
                continue;
            }
            let p = &mut self.nodes[n.parent as usize];
            p.size += n.size;
            p.alloc += n.alloc;
            p.files += n.files;
            p.dirs += n.dirs + n.is_dir() as u32;
            if n.mtime > p.mtime {
                p.mtime = n.mtime;
            }
        }
        self.generation += 1;
    }

    // ---------------------------------------------------------------- modifying

    fn add_up(&mut self, from: NodeId, size: u64, alloc: u64, files: u32, dirs: u32, mtime: i64) {
        let mut cur = from;
        while cur != NONE {
            let n = &mut self.nodes[cur as usize];
            n.size += size;
            n.alloc += alloc;
            n.files += files;
            n.dirs += dirs;
            if mtime > n.mtime {
                n.mtime = mtime;
            }
            cur = n.parent;
        }
    }

    /// Removes a node and everything below it; all ancestors' totals shrink
    /// accordingly. The ids stay allocated but are marked [`flags::DEAD`].
    pub fn remove(&mut self, id: NodeId) {
        if id == ROOT || !self.is_live(id) {
            return;
        }
        let n = self.nodes[id as usize];
        let dirs = n.dirs + n.is_dir() as u32;
        let mut cur = n.parent;
        while cur != NONE {
            let a = &mut self.nodes[cur as usize];
            a.size = a.size.saturating_sub(n.size);
            a.alloc = a.alloc.saturating_sub(n.alloc);
            a.files = a.files.saturating_sub(n.files);
            a.dirs = a.dirs.saturating_sub(dirs);
            cur = a.parent;
        }
        // Unlink from the parent's child list.
        let parent = n.parent as usize;
        if self.nodes[parent].first_child == id {
            self.nodes[parent].first_child = n.next_sibling;
        } else {
            let mut c = self.nodes[parent].first_child;
            while c != NONE {
                let next = self.nodes[c as usize].next_sibling;
                if next == id {
                    self.nodes[c as usize].next_sibling = n.next_sibling;
                    break;
                }
                c = next;
            }
        }
        // Mark the subtree dead.
        let mut stack = vec![id];
        while let Some(x) = stack.pop() {
            let mut c = self.nodes[x as usize].first_child;
            while c != NONE {
                stack.push(c);
                c = self.nodes[c as usize].next_sibling;
            }
            let node = &mut self.nodes[x as usize];
            node.flags |= flags::DEAD;
            self.dead += 1;
        }
        self.nodes[id as usize].next_sibling = NONE;
        self.generation += 1;
    }

    /// Copies everything below `other`'s virtual root under `parent` (totals of
    /// `parent` and its ancestors grow). `other` must be aggregated. Returns the
    /// new ids of `other`'s top-level nodes.
    pub fn graft(&mut self, parent: NodeId, other: &Tree) -> Vec<NodeId> {
        assert!(self.is_live(parent) && self.nodes[parent as usize].is_dir());
        if other.nodes.len() <= 1 {
            return Vec::new();
        }
        let offset = (self.nodes.len() - 1) as u32;
        let name_offset = self.names.len() as u32;
        assert!(
            self.nodes.len() + other.nodes.len() < NONE as usize - 1
                && self.names.len() + other.names.len() < u32::MAX as usize,
            "tree too large"
        );
        let ext_remap: Vec<u16> = other
            .exts
            .iter()
            .map(|e| {
                if e.is_empty() {
                    0
                } else {
                    self.intern_ext_str(e)
                }
            })
            .collect();
        let owner_remap: Vec<u16> = other.owners.iter().map(|o| self.intern_owner(o)).collect();
        self.names.extend_from_slice(&other.names);
        self.nodes.reserve(other.nodes.len() - 1);
        let remap = |x: NodeId| if x == NONE { NONE } else { x + offset };
        let mut tops = Vec::new();
        for (i, n) in other.nodes.iter().enumerate().skip(1) {
            let mut m = *n;
            let top = n.parent == ROOT;
            m.parent = if top { parent } else { n.parent + offset };
            m.first_child = remap(n.first_child);
            m.next_sibling = remap(n.next_sibling);
            m.name_off += name_offset;
            m.ext = ext_remap[n.ext as usize];
            m.owner = owner_remap.get(n.owner as usize).copied().unwrap_or(0);
            if top && !n.is_dead() {
                tops.push(i as u32 + offset);
            }
            self.nodes.push(m);
        }
        // Splice the new top-level nodes in front of the existing children.
        let old_first = self.nodes[parent as usize].first_child;
        for (k, &t) in tops.iter().enumerate() {
            self.nodes[t as usize].next_sibling = tops.get(k + 1).copied().unwrap_or(old_first);
        }
        if let Some(&first) = tops.first() {
            self.nodes[parent as usize].first_child = first;
        }
        for &t in &tops {
            let n = self.nodes[t as usize];
            self.add_up(
                parent,
                n.size,
                n.alloc,
                n.files,
                n.dirs + n.is_dir() as u32,
                n.mtime,
            );
        }
        self.generation += 1;
        tops
    }

    /// Replaces the node `old` with the first scan root of `fresh` (a rescan
    /// of the same folder). The new node keeps `old`'s name unless `old` is a
    /// scan root. Returns the id of the replacement.
    pub fn replace(&mut self, old: NodeId, fresh: &Tree) -> Option<NodeId> {
        if old == ROOT || !self.is_live(old) {
            return None;
        }
        let parent = self.nodes[old as usize].parent;
        let keep_name = !self.nodes[old as usize].has(flags::ROOT);
        let (off, len, owner) = {
            let n = &self.nodes[old as usize];
            (n.name_off, n.name_len, n.owner)
        };
        self.remove(old);
        let tops = self.graft(parent, fresh);
        let new = *tops.first()?;
        if keep_name {
            let n = &mut self.nodes[new as usize];
            n.name_off = off;
            n.name_len = len;
            n.flags &= !flags::ROOT;
            if n.owner == 0 {
                n.owner = owner;
            }
        }
        Some(new)
    }
}

/// The extension of a file name: the text after the last dot, if it looks
/// like one (1 to 12 characters, no spaces, and the name does not start
/// with that dot).
pub fn extension_of(name: &str) -> Option<&str> {
    let dot = name.rfind('.')?;
    if dot == 0 {
        return None;
    }
    let ext = &name[dot + 1..];
    if ext.is_empty() || ext.len() > 12 || ext.bytes().any(|b| b <= b' ') {
        return None;
    }
    Some(ext)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> (Tree, NodeId, NodeId, NodeId) {
        let mut t = Tree::new();
        let c = t.add_root("C:\\", 0);
        let docs = t.add(c, "Docs", flags::DIR, 0, 0, 100);
        t.add(docs, "a.TXT", 0, 1000, 4096, 500);
        t.add(docs, "b.txt", 0, 3000, 4096, 900);
        let deep = t.add(docs, "Deep", flags::DIR, 0, 0, 0);
        t.add(deep, "movie.mkv", 0, 1_000_000, 1_003_520, 700);
        t.add(
            c,
            "pagefile.sys",
            flags::SYSTEM | flags::HIDDEN,
            5000,
            8192,
            50,
        );
        t.aggregate();
        (t, c, docs, deep)
    }

    #[test]
    fn node_is_compact() {
        assert_eq!(std::mem::size_of::<Node>(), 56);
    }

    #[test]
    fn aggregation_sums_bottom_up() {
        let (t, c, docs, deep) = sample();
        assert_eq!(t.node(deep).size, 1_000_000);
        assert_eq!(t.node(deep).files, 1);
        assert_eq!(t.node(docs).size, 1_004_000);
        assert_eq!(t.node(docs).alloc, 4096 * 2 + 1_003_520);
        assert_eq!(t.node(docs).files, 3);
        assert_eq!(t.node(docs).dirs, 1);
        assert_eq!(t.node(docs).mtime, 900);
        assert_eq!(t.node(c).size, 1_009_000);
        assert_eq!(t.node(c).files, 4);
        assert_eq!(t.node(c).dirs, 2);
        assert_eq!(t.node(ROOT).size, 1_009_000);
        assert_eq!(t.node(ROOT).dirs, 3);
        // Aggregating twice gives the same result.
        let mut t2 = t.clone();
        t2.aggregate();
        assert_eq!(t2.node(ROOT).size, 1_009_000);
        assert_eq!(t2.node(ROOT).files, 4);
    }

    #[test]
    fn paths_names_and_extensions() {
        let (t, c, docs, deep) = sample();
        assert_eq!(t.path(c), "C:\\");
        assert_eq!(t.path(docs), "C:\\Docs");
        let movie = t.children(deep).next().unwrap();
        assert_eq!(t.path(movie), "C:\\Docs\\Deep\\movie.mkv");
        assert_eq!(t.path(ROOT), "");
        assert_eq!(t.ext_name(t.node(movie).ext), "mkv");
        assert_eq!(t.category(movie), Category::Video);
        // Extensions are case-insensitive and shared.
        let exts: Vec<u16> = t
            .children(docs)
            .filter(|&x| !t.node(x).is_dir())
            .map(|x| t.node(x).ext)
            .collect();
        assert_eq!(exts.len(), 2);
        assert_eq!(exts[0], exts[1]);
        assert_eq!(t.ext_id("TXT"), Some(exts[0]));
        assert_eq!(t.ext_id("nope"), None);
        assert_eq!(t.root_of(movie), c);
        assert_eq!(t.depth(movie), 4);
        assert!(t.is_within(movie, docs));
        assert!(!t.is_within(docs, deep));

        let mut d = Tree::new();
        let r = d.add_root("D:\\Projects", 0);
        let f = d.add(r, "x.rs", 0, 1, 1, 1);
        assert_eq!(d.path(f), "D:\\Projects\\x.rs");
    }

    #[test]
    fn extension_rules() {
        assert_eq!(extension_of("a.tar.gz"), Some("gz"));
        assert_eq!(extension_of(".gitignore"), None);
        assert_eq!(extension_of("noext"), None);
        assert_eq!(extension_of("trailing."), None);
        assert_eq!(extension_of("v1.2 final"), None);
        assert_eq!(extension_of("x.averyveryverylongext"), None);
    }

    #[test]
    fn utf16_names_match_utf8_names() {
        let mut t = Tree::new();
        let r = t.add_root("C:\\", 0);
        for name in [
            "Report.PDF",
            ".hidden",
            "no extension",
            "ünïcödé.Jpg",
            "x.y",
        ] {
            let wide: Vec<u16> = name.encode_utf16().collect();
            let a = t.add(r, name, 0, 1, 1, 0);
            let b = t.add_utf16(r, &wide, 0, 1, 1, 0);
            assert_eq!(t.name(a), t.name(b));
            assert_eq!(t.node(a).ext, t.node(b).ext, "{name}");
        }
        // A very long name still finds its extension.
        let long = format!("{}.Zip", "n".repeat(200));
        let wide: Vec<u16> = long.encode_utf16().collect();
        let id = t.add_utf16(r, &wide, 0, 1, 1, 0);
        assert_eq!(t.ext_name(t.node(id).ext), "zip");
        // Unpaired surrogate does not panic.
        let id = t.add_utf16(r, &[0x61, 0xD800, 0x62], 0, 1, 1, 0);
        assert_eq!(t.name(id), "a\u{FFFD}b");
    }

    #[test]
    fn hard_links_are_counted_once() {
        let mut t = Tree::new();
        let r = t.add_root("C:\\", 0);
        let a = t.add(r, "A", flags::DIR, 0, 0, 0);
        let b = t.add(r, "B", flags::DIR, 0, 0, 0);
        t.add(a, "big.bin", 0, 10_000, 12_288, 5);
        let link = t.add(b, "same.bin", flags::HARDLINK, 10_000, 12_288, 5);
        t.aggregate();
        assert_eq!(t.node(link).size, 0);
        assert_eq!(t.node(link).files, 0);
        assert_eq!(t.node(b).size, 0);
        assert_eq!(t.node(r).size, 10_000);
        assert_eq!(t.node(r).alloc, 12_288);
        assert_eq!(t.node(r).files, 1);
    }

    #[test]
    fn remove_updates_all_ancestors() {
        let (mut t, c, docs, deep) = sample();
        let g = t.generation();
        t.remove(deep);
        assert!(t.generation() > g);
        assert!(!t.is_live(deep));
        assert_eq!(t.node(docs).size, 4000);
        assert_eq!(t.node(docs).files, 2);
        assert_eq!(t.node(docs).dirs, 0);
        assert_eq!(t.node(c).size, 9000);
        assert_eq!(t.node(c).dirs, 1);
        assert_eq!(t.node(ROOT).files, 3);
        assert_eq!(t.children(docs).count(), 2);
        // Everything below is dead too and no longer visited.
        let mut seen = 0;
        t.walk(ROOT, |_, n| {
            assert!(!n.is_dead());
            seen += 1;
        });
        assert_eq!(seen, 6);
        // Removing again, or removing the root, changes nothing.
        t.remove(deep);
        t.remove(ROOT);
        assert_eq!(t.node(ROOT).size, 9000);
        // Remove a middle sibling and the first sibling.
        let kids: Vec<NodeId> = t.children(docs).collect();
        t.remove(kids[1]);
        t.remove(kids[0]);
        assert_eq!(t.children(docs).count(), 0);
        assert_eq!(t.node(docs).size, 0);
        assert_eq!(t.node(ROOT).size, 5000);
        // A full re-aggregation agrees with the incremental bookkeeping.
        let before = *t.node(ROOT);
        t.aggregate();
        assert_eq!(t.node(ROOT).size, before.size);
        assert_eq!(t.node(ROOT).files, before.files);
        assert_eq!(t.node(ROOT).dirs, before.dirs);
    }

    #[test]
    fn graft_and_replace() {
        let (mut t, c, docs, _) = sample();
        let mut other = Tree::new();
        let r = other.add_root("D:\\Media", 0);
        other.add(r, "song.flac", 0, 700, 4096, 2000);
        let sub = other.add(r, "Sub", flags::DIR, 0, 0, 0);
        other.add(sub, "clip.MP4", 0, 300, 4096, 10);
        other.aggregate();

        // A second scan root.
        let tops = t.graft(ROOT, &other);
        assert_eq!(tops.len(), 1);
        let d = tops[0];
        assert_eq!(t.path(d), "D:\\Media");
        assert_eq!(t.node(d).size, 1000);
        assert_eq!(t.node(ROOT).size, 1_009_000 + 1000);
        assert_eq!(t.node(ROOT).files, 6);
        assert_eq!(t.roots(), vec![c, d]);
        let mut names = Vec::new();
        t.walk(d, |id, _| names.push(t.path(id)));
        assert!(names.contains(&"D:\\Media\\Sub\\clip.MP4".to_string()));
        let clip = t
            .nodes()
            .iter()
            .position(|n| !n.is_dead() && !n.is_dir() && n.size == 300)
            .unwrap() as NodeId;
        assert_eq!(t.ext_name(t.node(clip).ext), "mp4");
        assert_eq!(t.category(clip), Category::Video);

        // Replace "Docs" by a rescan that now holds other content.
        let new = t.replace(docs, &other).unwrap();
        assert_eq!(t.name(new), "Docs");
        assert_eq!(t.path(new), "C:\\Docs");
        assert!(!t.node(new).has(flags::ROOT));
        assert_eq!(t.node(new).size, 1000);
        assert_eq!(t.node(c).size, 5000 + 1000);
        assert_eq!(t.node(c).files, 3);
        assert_eq!(t.node(c).dirs, 2);
        assert!(!t.is_live(docs));
        let snapshot = (t.node(ROOT).size, t.node(ROOT).files, t.node(ROOT).dirs);
        t.aggregate();
        assert_eq!(
            snapshot,
            (t.node(ROOT).size, t.node(ROOT).files, t.node(ROOT).dirs)
        );
    }

    #[test]
    fn compact_drops_dead_nodes_and_keeps_everything_else() {
        let (mut t, _c, docs, deep) = sample();
        t.remove(deep);
        assert_eq!(t.dead_count(), 2);
        let c2 = t.compact();
        assert_eq!(c2.dead_count(), 0);
        assert_eq!(c2.len(), t.len() - 2);
        let mut a = Vec::new();
        t.walk(ROOT, |id, n| a.push((t.path(id), n.size, n.files, n.ext)));
        let mut b = Vec::new();
        c2.walk(ROOT, |id, n| b.push((c2.path(id), n.size, n.files, n.ext)));
        a.sort();
        b.sort();
        assert_eq!(a, b);
        assert_eq!(c2.path(c2.roots()[0]), "C:\\");
        let _ = docs;
        // Still a valid tree for further edits.
        let mut c3 = c2.clone();
        let before = c3.node(ROOT).size;
        c3.aggregate();
        assert_eq!(c3.node(ROOT).size, before);
    }

    #[test]
    fn owners_are_interned() {
        let mut t = Tree::new();
        let r = t.add_root("C:\\", 0);
        let f = t.add(r, "f", 0, 1, 1, 0);
        let a = t.intern_owner("PC\\alex");
        assert_eq!(t.intern_owner("PC\\alex"), a);
        assert_eq!(t.intern_owner(""), 0);
        t.set_owner(f, a);
        assert_eq!(t.owner_name(t.node(f).owner), "PC\\alex");
        assert_eq!(t.owner_count(), 2);
    }
}
