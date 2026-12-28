//! Commit ids, root commit sets and the record of the last root walk.

use std::fmt;

/// A Git object id: 20 bytes for SHA-1 repositories, 32 bytes for SHA-256 repositories.
///
/// Ids of the two lengths never compare equal, and every SHA-1 id sorts before every SHA-256 id.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommitId {
    len: u8,
    bytes: [u8; 32],
}

impl CommitId {
    /// An id from its raw bytes, which must be 20 or 32 bytes long.
    pub fn from_bytes(raw: &[u8]) -> Result<Self, CommitIdError> {
        let mut bytes = [0u8; 32];
        let len = match raw.len() {
            20 => 20u8,
            32 => 32u8,
            _ => return Err(CommitIdError::Length),
        };
        for (out, b) in bytes.iter_mut().zip(raw) {
            *out = *b;
        }
        Ok(Self { len, bytes })
    }

    /// An id from 40 or 64 hexadecimal digits, in either letter case.
    pub fn parse_hex(text: &str) -> Result<Self, CommitIdError> {
        let digits = text.as_bytes();
        if digits.len() != 40 && digits.len() != 64 {
            return Err(CommitIdError::Length);
        }
        let mut bytes = [0u8; 32];
        for (out, &[hi, lo]) in bytes.iter_mut().zip(digits.as_chunks::<2>().0) {
            *out = (hex_value(hi)? << 4) | hex_value(lo)?;
        }
        Ok(Self { len: (digits.len() / 2) as u8, bytes })
    }

    /// The raw bytes: 20 or 32 of them.
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.get(..usize::from(self.len)).unwrap_or(&[])
    }
}

fn hex_value(digit: u8) -> Result<u8, CommitIdError> {
    match digit {
        b'0'..=b'9' => Ok(digit - b'0'),
        b'a'..=b'f' => Ok(digit - b'a' + 10),
        b'A'..=b'F' => Ok(digit - b'A' + 10),
        _ => Err(CommitIdError::Hex),
    }
}

impl fmt::Display for CommitId {
    /// Lowercase hexadecimal digits.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in self.as_bytes() {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CommitId({self})")
    }
}

/// Why a [`CommitId`] could not be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommitIdError {
    /// The id is not 20 or 32 bytes (40 or 64 hexadecimal digits) long.
    Length,
    /// The text holds a character that is not a hexadecimal digit.
    Hex,
}

impl fmt::Display for CommitIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length => f.write_str("a commit id is 40 or 64 hexadecimal digits long"),
            Self::Hex => f.write_str("a commit id holds a character that is not a hexadecimal digit"),
        }
    }
}

impl std::error::Error for CommitIdError {}

/// The root commits of a repository: the commits with no parent that its default branch
/// reaches, sorted and without repeats.
///
/// A subtree merge or a merge of unrelated histories adds a root, so one repository's set can
/// grow over time; [`RootSet::shares_root`] is the test two sets of one project pass.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct RootSet {
    ids: Vec<CommitId>,
}

impl RootSet {
    /// An empty set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `id`, and returns whether the set did not hold it before.
    pub fn insert(&mut self, id: CommitId) -> bool {
        match self.ids.binary_search(&id) {
            Ok(_) => false,
            Err(at) => {
                self.ids.insert(at, id);
                true
            }
        }
    }

    /// Whether the set holds `id`.
    pub fn contains(&self, id: &CommitId) -> bool {
        self.ids.binary_search(id).is_ok()
    }

    /// The number of root commits.
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// Whether the set holds no commit.
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// The root commits in sorted order.
    pub fn iter(&self) -> impl Iterator<Item = &CommitId> {
        self.ids.iter()
    }

    /// Whether the two sets hold at least one commit in common. It steps through both sorted
    /// sets once and does not allocate.
    pub fn shares_root(&self, other: &RootSet) -> bool {
        let (mut a, mut b) = (self.ids.iter().peekable(), other.ids.iter().peekable());
        while let (Some(x), Some(y)) = (a.peek(), b.peek()) {
            match x.cmp(y) {
                std::cmp::Ordering::Less => {
                    a.next();
                }
                std::cmp::Ordering::Greater => {
                    b.next();
                }
                std::cmp::Ordering::Equal => return true,
            }
        }
        false
    }
}

impl FromIterator<CommitId> for RootSet {
    fn from_iter<I: IntoIterator<Item = CommitId>>(iter: I) -> Self {
        let mut set = Self { ids: iter.into_iter().collect() };
        set.ids.sort_unstable();
        set.ids.dedup();
        set
    }
}

impl Extend<CommitId> for RootSet {
    /// Adds every id of `iter`. The set does not change when `iter` panics.
    fn extend<I: IntoIterator<Item = CommitId>>(&mut self, iter: I) {
        let mut new: Vec<CommitId> = iter.into_iter().collect();
        self.ids.append(&mut new);
        self.ids.sort_unstable();
        self.ids.dedup();
    }
}

/// What a root walk has to cover, from [`RootRecord::plan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalkPlan {
    /// The default branch still points at the recorded tip under the same history view.
    Current,
    /// Walk the commits the new tip reaches and this recorded tip does not, then pass the roots
    /// found to [`RootRecord::advance`].
    Since(CommitId),
    /// The recorded tip is no longer an ancestor of the new tip (the history was rewritten):
    /// walk the whole history and make a new [`RootRecord`].
    Full,
}

/// The root commits a walk found, and the default branch tip it walked from.
///
/// The caller keeps no record of a shallow clone. Its walk ends at commits that are not roots, and
/// after `git fetch --unshallow` the tip is the same, so [`RootRecord::plan`] would keep them.
/// Rebuild the record if the reader's effective commit graph changes, for example when it honors
/// replacement refs or grafts and those inputs change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootRecord {
    tip: CommitId,
    roots: RootSet,
}

impl RootRecord {
    /// The result of a walk of the whole history from `tip`.
    pub fn new(tip: CommitId, roots: RootSet) -> Self {
        Self { tip, roots }
    }

    /// The tip the record was last walked to.
    pub fn tip(&self) -> &CommitId {
        &self.tip
    }

    /// The root commits found so far.
    pub fn roots(&self) -> &RootSet {
        &self.roots
    }

    /// What to walk now that the default branch points at `tip`. `recorded_tip_is_ancestor` is
    /// whether the recorded tip is reachable from `tip`, as the caller's repository reader finds
    /// it. Use the same history view as the walk that produced this record.
    pub fn plan(&self, tip: &CommitId, recorded_tip_is_ancestor: bool) -> WalkPlan {
        if *tip == self.tip {
            WalkPlan::Current
        } else if recorded_tip_is_ancestor {
            WalkPlan::Since(self.tip)
        } else {
            WalkPlan::Full
        }
    }

    /// Records a [`WalkPlan::Since`] walk up to `tip` that found `new_roots`. The roots found
    /// before are kept, since the new tip still reaches them. The record does not change when
    /// `new_roots` panics.
    pub fn advance(&mut self, tip: CommitId, new_roots: impl IntoIterator<Item = CommitId>) {
        self.roots.extend(new_roots);
        self.tip = tip;
    }
}
