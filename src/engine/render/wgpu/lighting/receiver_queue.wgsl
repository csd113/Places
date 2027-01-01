// Each batch starts with a count and an indirect dispatch. The pixel
// queue is always present. The main view can append two history words
// per pixel, extended jobs and the per-cell change flags.
struct Batch {
    size: atomic<u32>,
    width: u32,
    height: atomic<u32>,
    depth: u32,
};
// Four rows of 64 threads per column. Unlike the pixel batches the
// overflow path grows the width to scan the entire power-of-two table.
struct PathRequests {
    size: atomic<u32>,
    width: atomic<u32>,
    height: u32,
    depth: u32,
};
struct Queue {
    primary: Batch,
    extended: Batch,
    requests: PathRequests,
    pixels: array<vec2<u32>>,
};

// An exact path added a contributor after the plane-only support check.
const GAINED_SUPPORT = 1u<<24u;
const SUPPORT_LIMIT: u32 = 131072u;
const SUPPORT_ROW: u32 = 256u;

const CELL_CAPACITY: u32 = 65536u;

// The outer sampler can still reach a valid site from a base two cells
// below the minimum or one cell above the last site on any axis.
fn fine_domains(view: ProbeView) -> u32 {
    let size = view.size_frame.xyz+3u;
    return size.x*size.y*size.z;
}

fn domain_origin(view: ProbeView, index: u32, outer: bool) -> vec3<i32> {
    let dims = vec3<u32>(probe_size(view,outer))+3u;
    let local = vec3<u32>(index%dims.x,(index/dims.x)%dims.y,index/(dims.x*dims.y));
    return probe_minimum(view,outer)-2+vec3<i32>(local);
}

// Only a main queue with request scratch includes the cell-sized tail.
// Captures and transparent bindings never publish compact requests.
fn has_requests(capacity: u32, area: u32) -> bool {
    return capacity>=area+SUPPORT_LIMIT+CELL_CAPACITY;
}

// On the main view, two optional history words per pixel separate the queues.
// Captures append at most one job per pixel directly after the first queue.
fn has_history(capacity: u32, area: u32) -> bool {
    // Captures may borrow the world-space index, never the pixel history.
    return capacity>=3u*area+SUPPORT_LIMIT+CELL_CAPACITY;
}

fn support_index(area: u32, slot: u32) -> u32 {
    return select(area,3u*area,has_history(arrayLength(&jobs.pixels),area))+slot;
}

// Requests occupy the same range as extended jobs, before refinement.
// Counting back from the cell flags also works in the refresh shader,
// which has no screen texture binding.
fn request_index(capacity: u32, slot: u32) -> u32 {
    return capacity-CELL_CAPACITY-1u-slot;
}
