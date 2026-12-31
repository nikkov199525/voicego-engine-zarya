//! Optional compact dictionary of Russian word forms. The compiler interns
//! equivalent suffixes as it finishes each sorted prefix. At synthesis time
//! all words share a single immutable buffer, including across overlays.
use std::collections::HashMap;
use std::io::{BufRead, Read};
use std::path::Path;

const MAGIC: &[u8; 8] = b"ZARYAS01";
const HEADER: usize = MAGIC.len() + 4;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const LETTER_BITS: u32 = 5; // а ... я, excluding ё which carries its own stress
const ALPHABET: usize = 1 << LETTER_BITS;

fn vowel(code: u8) -> bool {
    "аеиоуыэюя".contains(char::from_u32('а' as u32 + u32::from(code)).unwrap())
}

#[derive(Default, Hash, PartialEq, Eq)]
struct Node {
    stress: u8,
    edges: Vec<u32>,
}

#[derive(Default)]
struct Builder {
    known: HashMap<Node, u32>,
    data: Vec<u32>,
}

impl Builder {
    fn intern(&mut self, node: Node) -> Result<u32, String> {
        if let Some(&offset) = self.known.get(&node) {
            return Ok(offset);
        }
        let offset = self.data.len();
        if offset + 1 + node.edges.len() > (MAX_BYTES - HEADER) / 4 {
            return Err("stress index exceeds size limit".into());
        }
        self.data
            .push((node.edges.len() as u32) << 8 | u32::from(node.stress));
        self.data.extend_from_slice(&node.edges);
        self.known.insert(node, offset as u32);
        Ok(offset as u32)
    }

    fn finish_suffix(&mut self, path: &mut Vec<(u8, Node)>, depth: usize) -> Result<(), String> {
        while path.len() > depth + 1 {
            let (letter, node) = path.pop().unwrap();
            let child = self.intern(node)?;
            path.last_mut()
                .unwrap()
                .1
                .edges
                .push((child << LETTER_BITS) | u32::from(letter));
        }
        Ok(())
    }
}

/// Compile strictly sorted, unique lowercase Russian words and 1-based
/// vowel ordinals, separated by a tab. No pack or other files are modified.
pub fn compile(input: impl BufRead) -> Result<Vec<u8>, String> {
    let mut builder = Builder::default();
    let mut path = vec![(0, Node::default())];
    let mut previous = String::new();
    for (i, line) in input.lines().enumerate() {
        let line = line.map_err(|e| e.to_string())?;
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let invalid = || format!("line {}: expected a sorted word and 1-based stress", i + 1);
        let (word, ordinal) = line.split_once('\t').ok_or_else(invalid)?;
        let stress = ordinal.parse::<u8>().map_err(|_| invalid())?;
        if word <= previous.as_str()
            || stress == 0
            || !word.chars().all(|c| ('а'..='я').contains(&c))
        {
            return Err(invalid());
        }
        let common = previous
            .chars()
            .zip(word.chars())
            .take_while(|(a, b)| a == b)
            .count();
        builder.finish_suffix(&mut path, common)?;
        let mut vowels = 0;
        for (j, c) in word.chars().enumerate() {
            let letter = (c as u32 - 'а' as u32) as u8;
            vowels += usize::from(vowel(letter));
            if j >= common {
                path.push((letter, Node::default()));
            }
        }
        if stress as usize > vowels {
            return Err(invalid());
        }
        path.last_mut().unwrap().1.stress = stress;
        previous.clear();
        previous.push_str(word);
    }
    if previous.is_empty() {
        return Err("empty stress dictionary".into());
    }
    builder.finish_suffix(&mut path, 0)?;
    builder.intern(path.pop().unwrap().1)?;
    let mut bytes = Vec::with_capacity(HEADER + builder.data.len() * 4);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&(builder.data.len() as u32).to_le_bytes());
    for value in builder.data {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    Ok(bytes)
}

#[derive(Debug)]
pub(crate) struct Index {
    data: Vec<u8>,
    root: usize,
    pub len: usize,
}

fn entry(data: &[u8], pos: usize) -> u32 {
    let offset = HEADER + pos * 4;
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

impl Index {
    pub fn load(pack: &Path) -> Result<Option<Self>, String> {
        Self::load_file(&pack.join("stress.zlex"))
    }

    pub fn load_file(path: &Path) -> Result<Option<Self>, String> {
        let err = |e| format!("{}: {e}", path.display());
        let file = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(err(e)),
        };
        let mut data = Vec::new();
        file.take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut data)
            .map_err(err)?;
        Self::parse(data)
            .map(Some)
            .ok_or_else(|| format!("{}: invalid stress index", path.display()))
    }

    // Children precede their parents. Validate every link, count accepted
    // forms and propagate the minimum number of vowels needed in each prefix.
    fn parse(data: Vec<u8>) -> Option<Self> {
        if !data.starts_with(MAGIC) || data.len() > MAX_BYTES || data.len() % 4 != 0 {
            return None;
        }
        let size = u32::from_le_bytes(data.get(MAGIC.len()..HEADER)?.try_into().ok()?) as usize;
        if size != (data.len() - HEADER) / 4 {
            return None;
        }
        let mut counts = vec![0u32; size];
        let mut required = vec![0u8; size];
        let mut root = 0;
        let mut pos = 0;
        while pos < size {
            root = pos;
            let header = entry(&data, pos);
            let mut vowels = header as u8;
            let mut count = u32::from(vowels > 0);
            let degree = (header >> 8) as usize;
            if degree > ALPHABET || pos + degree >= size {
                return None;
            }
            let mut prev = None;
            for i in pos + 1..=pos + degree {
                let edge = entry(&data, i);
                let child = (edge >> LETTER_BITS) as usize;
                let letter = (edge as usize % ALPHABET) as u8;
                if child >= pos || counts[child] == 0 || prev.is_some_and(|p| p >= letter) {
                    return None;
                }
                prev = Some(letter);
                count = count.checked_add(counts[child])?;
                vowels = vowels.max(required[child].saturating_sub(u8::from(vowel(letter))));
            }
            if count == 0 {
                return None;
            }
            counts[pos] = count;
            required[pos] = vowels;
            pos += 1 + degree;
        }
        if size == 0 || required[root] != 0 {
            return None;
        }
        Some(Self {
            data,
            root,
            len: counts[root] as usize,
        })
    }

    pub fn get(&self, word: &str) -> Option<usize> {
        let mut pos = self.root;
        for c in word.chars() {
            if !('а'..='я').contains(&c) {
                return None;
            }
            let code = c as u32 - 'а' as u32;
            let n = (entry(&self.data, pos) >> 8) as usize;
            let edge = (pos + 1..=pos + n)
                .map(|p| entry(&self.data, p))
                .find(|v| v % ALPHABET as u32 == code)?;
            pos = (edge >> LETTER_BITS) as usize;
        }
        (entry(&self.data, pos) as u8)
            .checked_sub(1)
            .map(usize::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_words_with_shared_suffixes_and_prefixes() {
        let input = "ба\t1\nбара\t2\nбары\t1\nвара\t2\nвары\t1\nязык\t2\n";
        let index = Index::parse(compile(input.as_bytes()).unwrap()).unwrap();
        assert_eq!(index.len, 6);
        for (word, expected) in [
            ("ба", 0),
            ("бара", 1),
            ("бары", 0),
            ("вара", 1),
            ("вары", 0),
            ("язык", 1),
        ] {
            assert_eq!(index.get(word), Some(expected));
        }
        for word in ["", "бар", "барах", "ва", "вараа", "ё", "abc", "😊"] {
            assert_eq!(index.get(word), None);
        }
    }

    #[test]
    fn invalid_input_and_damaged_links_fail_closed() {
        for input in [
            "",
            "а\t0",
            "а\t2",
            "мёд\t1",
            "а\t1\nа\t1",
            "я\t1\nа\t1",
            "а x",
            "w\t1",
        ] {
            assert!(compile(input.as_bytes()).is_err());
        }
        let valid = compile("а\t1\nя\t1".as_bytes()).unwrap();
        for n in 0..valid.len() {
            assert!(Index::parse(valid[..n].to_vec()).is_none());
        }
        for (index, bad) in [(0, 2u32), (1, 0), (1, u32::MAX), (2, 32), (3, 0)] {
            let mut bytes = valid.clone();
            let first = HEADER + index * 4;
            bytes[first..first + 4].copy_from_slice(&bad.to_le_bytes());
            assert!(Index::parse(bytes).is_none());
        }
    }
}
