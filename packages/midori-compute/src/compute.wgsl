// The compute shader: a mixing hash, and a count of the elements whose hash is
// divisible by seven.
//
// Integer arithmetic on purpose. A float sum would agree only to a tolerance,
// and the claim this lane makes is that the GPU's answer and the CPU's answer
// are *the same number* — a tolerance would turn "the same" into "close
// enough", which is exactly the kind of quiet weakening this project keeps
// having to undo. Every tier of the dispatch must produce the same count.

struct Parameters {
    // How many elements this dispatch covers.
    count: u32,
    // Where in the sequence they start, so a tier that is dispatched in more
    // than one pass covers a contiguous range.
    first: u32,
    // Room for padding, so the struct is 16-byte aligned.
    _pad0: u32,
    _pad1: u32,
};

@group(0) @binding(0) var<uniform> parameters: Parameters;
// The counter, and the stride: one `atomic<u32>` per pass, so a second pass
// adds to the same total rather than replacing it.
@group(0) @binding(1) var<storage, read_write> tally: array<atomic<u32>, 1>;

// The same hash the CPU runs, so the two can be compared element by element.
fn hash_of(index: u32) -> u32 {
    var h: u32 = index * 2654435761u;
    h = h ^ (index >> 13u);
    h = h * 2246822519u;
    h = h ^ (h >> 15u);
    return h;
}

@compute @workgroup_size(64)
fn count(@builtin(global_invocation_id) id: vec3<u32>) {
    let local = id.x;
    if local >= parameters.count {
        return;
    }
    let index = parameters.first + local;
    if hash_of(index) % 7u == 0u {
        atomicAdd(&tally[0], 1u);
    }
}
