//! Flacher Byte-Präfixbaum für Wörterbuchabfragen der Kompositazerlegung.

/// Kompakter Knoten für den cache-lokalen [`FlatTrie`] (WP-15).
#[derive(Clone, Copy, Debug, Default)]
struct FlatTrieNode {
    /// Start-Index der ausgehenden Kanten im globalen `edges`-Array.
    edges_start: u32,
    /// Anzahl der ausgehenden Kanten dieses Knotens.
    edges_len: u16,
    /// Markiert, ob an diesem Knoten ein vollständiges Wörterbuch-Wort endet.
    is_terminal: bool,
}

/// Cache-lokaler, flacher Byte-Trie ohne `HashMap`-Pointer-Chasing (WP-15).
///
/// Speichert alle Knoten in einem zusammenhängenden `Vec<FlatTrieNode>` und alle
/// ausgehenden Kanten sortiert nach `(parent, byte)` in einem `Vec<(u8, u32)>`.
/// Ermöglicht inkrementelles Präfix-Stepping (`step(node, byte)`) in O(1) ohne Allokationen.
#[derive(Clone, Debug)]
pub(crate) struct FlatTrie {
    nodes: Vec<FlatTrieNode>,
    edges: Vec<(u8, u32)>,
}

/// Interner Builder-Knoten für die einmalige Konstruktion eines [`FlatTrie`].
#[derive(Default)]
struct BuilderNode {
    is_terminal: bool,
    children: Vec<(u8, usize)>,
}

/// Saturierende Konvertierung `usize -> u32` (Knotenzahl ist praktisch durch den RAM begrenzt).
#[inline]
fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

impl FlatTrie {
    /// Baut einen kompakten [`FlatTrie`] aus einem Iterator über Wörter (UTF-8-Bytes).
    pub(crate) fn from_words<I, S>(words: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut builder = vec![BuilderNode::default()];
        for word in words {
            Self::insert_builder(&mut builder, word.as_ref().as_bytes());
        }
        Self::compile_builder(&builder)
    }

    fn insert_builder(builder: &mut Vec<BuilderNode>, bytes: &[u8]) {
        let mut curr = 0usize;
        for &b in bytes {
            let next_opt = builder.get(curr).and_then(|node| {
                node.children
                    .iter()
                    .find(|(ch, _)| *ch == b)
                    .map(|(_, idx)| *idx)
            });
            curr = if let Some(idx) = next_opt {
                idx
            } else {
                let new_idx = builder.len();
                builder.push(BuilderNode::default());
                if let Some(parent) = builder.get_mut(curr) {
                    parent.children.push((b, new_idx));
                }
                new_idx
            };
        }
        if let Some(node) = builder.get_mut(curr) {
            node.is_terminal = true;
        }
    }

    fn compile_builder(builder: &[BuilderNode]) -> Self {
        let mut nodes = Vec::with_capacity(builder.len());
        let total_edges: usize = builder.iter().map(|n| n.children.len()).sum();
        let mut edges = Vec::with_capacity(total_edges);

        // BFS-Reihenfolge verbessert L1-Cache-Lokalität für kurze Präfixe.
        let mut bfs_order = Vec::with_capacity(builder.len());
        let mut remap = vec![0u32; builder.len()];
        bfs_order.push(0usize);
        let mut head = 0usize;
        while let Some(&b_idx) = bfs_order.get(head) {
            if let Some(slot) = remap.get_mut(b_idx) {
                *slot = to_u32(head);
            }
            head += 1;
            let Some(b_node) = builder.get(b_idx) else {
                continue;
            };
            let mut sorted_children = b_node.children.clone();
            sorted_children.sort_unstable_by_key(|(b, _)| *b);
            for &(_, child_b_idx) in &sorted_children {
                bfs_order.push(child_b_idx);
            }
        }

        for &b_idx in &bfs_order {
            let Some(b_node) = builder.get(b_idx) else {
                continue;
            };
            let edges_start = to_u32(edges.len());
            let mut sorted_children = b_node.children.clone();
            sorted_children.sort_unstable_by_key(|(b, _)| *b);
            for &(byte, child_b_idx) in &sorted_children {
                edges.push((byte, remap.get(child_b_idx).copied().unwrap_or_default()));
            }
            nodes.push(FlatTrieNode {
                edges_start,
                edges_len: u16::try_from(sorted_children.len()).unwrap_or(u16::MAX),
                is_terminal: b_node.is_terminal,
            });
        }

        Self { nodes, edges }
    }

    /// Liefert den Wurzel-Knotenindex (`0`).
    #[inline]
    pub(crate) const fn root(&self) -> u32 {
        0
    }

    /// Prüft, ob der angegebene Knoten ein terminales Wörterbuch-Wort markiert.
    #[inline]
    pub(crate) fn is_terminal(&self, node: u32) -> bool {
        self.nodes
            .get(node as usize)
            .map(|n| n.is_terminal)
            .unwrap_or(false)
    }

    /// Geht im Trie einen einzelnen Byte-Schritt ab `node` weiter.
    ///
    /// Verwendet lineare Suche bei `<= 8` Kanten (cache-optimal) und binäre Suche darüber.
    #[inline]
    pub(crate) fn step(&self, node: u32, byte: u8) -> Option<u32> {
        let n = *self.nodes.get(node as usize)?;
        let start = n.edges_start as usize;
        let len = usize::from(n.edges_len);
        if len == 0 {
            return None;
        }
        let slice = self.edges.get(start..start.checked_add(len)?)?;
        if len <= 8 {
            for &(b, next) in slice {
                if b == byte {
                    return Some(next);
                }
                if b > byte {
                    return None;
                }
            }
            None
        } else {
            #[expect(
                clippy::disallowed_methods,
                reason = "D-93/none-is-meaning: Err(idx) von binary_search heißt nur: Byte nicht vorhanden"
            )]
            slice
                .binary_search_by_key(&byte, |&(b, _)| b)
                .ok()
                .and_then(|idx| slice.get(idx))
                .map(|&(_, next)| next)
        }
    }
}
