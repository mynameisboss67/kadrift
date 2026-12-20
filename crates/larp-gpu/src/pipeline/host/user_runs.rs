use larp_shader::RootType;
use larp_shader::emit::UserData;

const MIN_RUN: usize = 8;
const MAX_LAYOUT: usize = 64;

pub(crate) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_ROOT_CONSTANT_RUNS").as_deref() == Ok("1"))
}

#[derive(Clone, Copy)]
pub(crate) struct Run {
    first: u8,
    len: u8,
    pub(crate) slot: u8,
    dst: u32,
    src: u32,
}

impl Run {
    // False leaves the caller on the scalar path, including any diagnostics.
    // On a bound but short root the scalar path returned zero past its end.
    #[inline]
    pub(crate) fn write(self, source: &[u32], dest: &mut [u32]) -> bool {
        let n = usize::from(self.len);
        let Some(dst) = dest
            .get_mut(self.dst as usize..)
            .and_then(|d| d.get_mut(..n))
        else {
            return false;
        };
        let src = source.get(self.src as usize..).unwrap_or_default();
        let k = n.min(src.len());
        dst[..k].copy_from_slice(&src[..k]);
        dst[k..].fill(0);
        true
    }
}

#[derive(Default)]
pub(crate) struct Runs(Box<[Run]>, pub(crate) bool);

impl Runs {
    // A translated plan is shared and immutable. No index, value, root reference,
    // command buffer, or other per-draw state is retained between binds.
    pub(crate) fn new(users: &[UserData], enabled: bool) -> Self {
        if (!enabled && !crate::hotpath::enabled()) || !(MIN_RUN..=MAX_LAYOUT).contains(&users.len()) {
            return Self::default();
        }
        let mut runs = Vec::new();
        let mut i = 0;
        while i < users.len() {
            let first = users[i];
            if first.root != RootType::Constants {
                i += 1;
                continue;
            }
            let mut j = i + 1;
            while let Some(u) = users.get(j) {
                let offset = (j - i) as u32;
                if u.root != RootType::Constants
                    || u.slot != first.slot
                    || first.index.checked_add(offset) != Some(u.index)
                    || first.dword.checked_add(offset) != Some(u.dword)
                {
                    break;
                }
                j += 1;
            }
            if j - i >= MIN_RUN {
                runs.push(Run {
                    first: i as u8,
                    len: (j - i) as u8,
                    slot: first.slot,
                    dst: first.index,
                    src: first.dword,
                });
            }
            i = j;
        }
        Self(runs.into_boxed_slice(), enabled)
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    // Only with the same translated user-data layout from which this plan was
    // created. Yield disjoint ranges in declaration order, never by slot.
    #[inline]
    pub(crate) fn groups<'a>(&'a self, users: &'a [UserData]) -> Groups<'a> {
        Groups {
            rem: users,
            todo: &self.0,
            processed: 0,
        }
    }
}

pub(crate) struct Groups<'a> {
    rem: &'a [UserData],
    todo: &'a [Run],
    processed: usize,
}

impl<'a> Iterator for Groups<'a> {
    type Item = (&'a [UserData], Option<Run>);
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.rem.is_empty() {
            return None;
        }
        let (size, block) = match self.todo.split_first() {
            None => (self.rem.len(), None),
            Some((r, tail)) if usize::from(r.first) == self.processed => {
                self.todo = tail;
                (usize::from(r.len), Some(*r))
            }
            Some((r, _)) => (usize::from(r.first) - self.processed, None),
        };
        let (part, rest) = self.rem.split_at(size);
        self.processed += size;
        self.rem = rest;
        Some((part, block))
    }
}
