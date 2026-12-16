use std::collections::{BTreeMap, HashMap, VecDeque};
use std::env;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

#[derive(Default)]
struct TrieNode {
    is_suffix: bool,
    has_wildcard: bool,
    is_exception: bool,
    children: BTreeMap<Vec<u8>, TrieNode>,
}

const TABLE_SIZE: usize = 16384;
const TABLE_MASK: usize = TABLE_SIZE - 1;
const ROOT_PARENT: u16 = u16::MAX - 1;

#[inline]
fn hash_edge(parent: u16, b: &[u8]) -> usize {
    let len = b.len();
    let mut h = (parent as u64).wrapping_mul(0x517c_c1b7_2722_0a95) ^ (len as u64);
    if len >= 8 {
        let mut i = 0;
        while i + 8 <= len {
            let w = u64::from_le_bytes([
                b[i],
                b[i + 1],
                b[i + 2],
                b[i + 3],
                b[i + 4],
                b[i + 5],
                b[i + 6],
                b[i + 7],
            ]);
            h = (h.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
            i += 8;
        }
        if i < len {
            let tail = u64::from_le_bytes([
                b[len - 8],
                b[len - 7],
                b[len - 6],
                b[len - 5],
                b[len - 4],
                b[len - 3],
                b[len - 2],
                b[len - 1],
            ]);
            h = (h.rotate_left(5) ^ tail).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    } else if len >= 4 {
        let lo = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u64;
        let hi = u32::from_le_bytes([b[len - 4], b[len - 3], b[len - 2], b[len - 1]]) as u64;
        h = (h ^ lo ^ (hi << 32)).wrapping_mul(0x517c_c1b7_2722_0a95);
    } else if len > 0 {
        let w = (b[0] as u64) | ((b[len >> 1] as u64) << 8) | ((b[len - 1] as u64) << 16);
        h = (h ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    ((h ^ (h >> 32)) as usize) & TABLE_MASK
}

fn main() {
    println!("cargo:rerun-if-changed=psl_rules.txt");
    let rules_text = fs::read_to_string("psl_rules.txt").expect("failed to read psl_rules.txt");

    let mut root = TrieNode::default();

    for line in rules_text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (is_exception, is_wildcard, domain) = if let Some(rest) = line.strip_prefix('!') {
            (true, false, rest)
        } else if let Some(rest) = line.strip_prefix("*.") {
            (false, true, rest)
        } else {
            (false, false, line)
        };

        let mut cur = &mut root;
        for label in domain.rsplit('.') {
            cur = cur.children.entry(label.as_bytes().to_vec()).or_default();
        }
        if is_exception {
            cur.is_exception = true;
        } else if is_wildcard {
            cur.has_wildcard = true;
        } else {
            cur.is_suffix = true;
        }
    }

    #[derive(Clone, Copy)]
    struct Entry {
        label_and_flags: u32,
        parent: u16,
        id: u16,
    }

    let mut labels_blob: Vec<u8> = Vec::with_capacity(60_000);
    let mut label_offsets: HashMap<Vec<u8>, u32> = HashMap::new();

    let mut intern_label = |label: &[u8]| -> (u32, u8) {
        let len = u8::try_from(label.len()).expect("label too long");
        if let Some(&off) = label_offsets.get(label) {
            return (off, len);
        }
        let off = u32::try_from(labels_blob.len()).expect("labels blob overflow");
        labels_blob.extend_from_slice(label);
        label_offsets.insert(label.to_vec(), off);
        (off, len)
    };

    let mut table = vec![
        Entry {
            label_and_flags: 0,
            parent: u16::MAX,
            id: 0,
        };
        TABLE_SIZE
    ];

    let mut next_id: u16 = 0;
    let mut queue: VecDeque<(&TrieNode, u16)> = VecDeque::new();
    queue.push_back((&root, ROOT_PARENT));

    while let Some((node, parent_id)) = queue.pop_front() {
        for (label, child) in &node.children {
            let id = next_id;
            next_id = next_id.checked_add(1).expect("too many nodes");
            assert!(id < ROOT_PARENT, "node id collided with sentinel");

            let (label_off, label_len) = intern_label(label);
            let has_children = !child.children.is_empty();
            let flags = (child.is_suffix as u32)
                | ((child.has_wildcard as u32) << 1)
                | ((child.is_exception as u32) << 2)
                | ((has_children as u32) << 3);
            let label_and_flags = label_off | ((label_len as u32) << 20) | (flags << 26);

            let mut slot = hash_edge(parent_id, label);
            while table[slot].parent != u16::MAX {
                slot = (slot + 1) & TABLE_MASK;
            }
            table[slot] = Entry {
                label_and_flags,
                parent: parent_id,
                id,
            };

            if has_children {
                queue.push_back((child, id));
            }
        }
    }

    assert!(labels_blob.len() < (1 << 20), "labels blob > 1MB");

    let out_dir = env::var_os("OUT_DIR").unwrap();
    let dest_path = Path::new(&out_dir).join("psl_table.rs");
    let mut out = BufWriter::new(File::create(dest_path).unwrap());

    writeln!(out, "static LABELS: [u8; {}] = [", labels_blob.len()).unwrap();
    for chunk in labels_blob.chunks(24) {
        write!(out, "    ").unwrap();
        for b in chunk {
            write!(out, "{b},").unwrap();
        }
        writeln!(out).unwrap();
    }
    writeln!(out, "];").unwrap();

    writeln!(out, "static TABLE: [Entry; {}] = [", TABLE_SIZE).unwrap();
    for e in &table {
        writeln!(
            out,
            "    Entry {{ label_and_flags: {}, parent: {}, id: {} }},",
            e.label_and_flags, e.parent, e.id
        )
        .unwrap();
    }
    writeln!(out, "];").unwrap();
}
