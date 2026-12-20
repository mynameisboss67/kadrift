#[derive(Default)]
pub(super) struct BindOnce {
    last: Option<usize>,
}

impl BindOnce {
    #[inline]
    pub(super) fn necessary(&mut self, pass: usize, reuse: bool) -> bool {
        !reuse || self.last.replace(pass) != Some(pass)
    }
}
