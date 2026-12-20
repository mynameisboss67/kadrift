/// Detach only the layout's ownership of older alias heaps. Resources, tile
/// mappings and recording/submitted command lists keep their own references.
/// Do not scan or change any shader-visible slot here.
pub(super) fn take_older<T>(layouts: &mut Vec<T>, generation: u64, placed: impl Fn(&T) -> u64, idle_metadata: impl Fn(&T) -> bool) -> Vec<T> {
    let mut stale = Vec::new();
    if generation < 2 { return stale; }
    for i in (0..layouts.len()).rev() {
        if placed(&layouts[i]) < generation && idle_metadata(&layouts[i]) {
            stale.push(layouts.remove(i));
        }
    }
    stale
}
