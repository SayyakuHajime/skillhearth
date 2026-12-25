#[global_allocator]
static ALLOC: monty_alloc::LimitedAllocator = monty_alloc::LimitedAllocator;

fn main() {
    skillhearth::sandbox::mark_worker_capable();
    skillhearth::cli::run();
}
