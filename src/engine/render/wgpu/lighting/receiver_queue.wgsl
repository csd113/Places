// Each batch starts with a count and an indirect dispatch. The pixel
// queue is always present. The main view can append two history words
// per pixel, extended jobs and the per-cell change flags.
struct Batch {
    size: atomic<u32>,
    width: u32,
    height: atomic<u32>,
    depth: u32,
};
struct Queue {
    primary: Batch,
    extended: Batch,
    requests: atomic<u32>,
    pixels: array<vec2<u32>>,
};

const SUPPORT_LIMIT: u32 = 131072u;
const SUPPORT_ROW: u32 = 256u;

const CELL_CAPACITY: u32 = 65536u;

// On the main view, two history words per pixel separate the two queues.
// Captures append at most one job per pixel directly after the first queue.
fn support_index(area: u32, slot: u32) -> u32 {
    return select(area,3u*area,arrayLength(&patches)>1u)+slot;
}

// Requests occupy the same range as extended jobs, before refinement.
// Counting back from the cell flags also works in the refresh shader,
// which has no screen texture binding.
fn request_index(capacity: u32, slot: u32) -> u32 {
    return capacity-CELL_CAPACITY-1u-slot;
}
