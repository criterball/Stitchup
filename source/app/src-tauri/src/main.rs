#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// WebKitGTK's DMABUF renderer needs real 3D graphics. In a virtual machine, or
/// without a graphics driver, the window stays blank for many seconds, so the
/// plain renderer is used there. WEBKIT_DISABLE_DMABUF_RENDERER set by the user wins.
#[cfg(target_os = "linux")]
fn choose_renderer() {
    const VAR: &str = "WEBKIT_DISABLE_DMABUF_RENDERER";
    if std::env::var_os(VAR).is_some() {
        return;
    }
    let gpu = std::fs::read_dir("/dev/dri").is_ok_and(|d| d.flatten().any(|e| e.file_name().to_string_lossy().starts_with("renderD")));
    let machine = ["sys_vendor", "product_name"].iter().filter_map(|f| std::fs::read_to_string(format!("/sys/class/dmi/id/{f}")).ok()).collect::<String>().to_lowercase();
    let virtual_pc = ["vmware", "virtualbox", "innotek", "qemu", "kvm", "virtual machine", "parallels", "xen"].iter().any(|v| machine.contains(v));
    if !gpu || virtual_pc {
        std::env::set_var(VAR, "1");
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    choose_renderer();
    stitchup_lib::run()
}