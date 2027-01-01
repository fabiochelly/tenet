//! L'interface du module base de données : la vue que Tenet intègre
//! (`app::App::embedded`).

pub mod app;
mod edit;
mod editor;
#[allow(dead_code)]
pub mod fonts;
mod grid;
mod hist;
#[allow(dead_code)]
pub mod icons;
mod menu;
mod session;
pub mod host;
mod aifix;
mod tabs;
mod theme;
mod view;
mod widgets;

/// Keeps the buffers of a frame in the heap. glibc gives each large block its own mapping and
/// hands it back when freed: the vertices of a frame (some hundred kilobytes) were mapped, their
/// pages faulted in and unmapped at every frame, which tripled the time of a frame of the welcome
/// page. Blocks of 4 MB and more (a large result) still go back to the system at once.
pub fn tune_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: two integer settings of glibc's allocator, which takes its own lock.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 4 << 20);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 8 << 20);
    }
}

