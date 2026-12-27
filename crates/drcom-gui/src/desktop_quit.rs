//! System quit requests must go through the same logout and cleanup as the
//! explicit quit button. No allocation, logging or locking in a signal handler.
use std::sync::atomic::{AtomicBool, Ordering};

static REQUESTED: AtomicBool = AtomicBool::new(false);
extern "C" fn signal_quit(_: libc::c_int) {
    REQUESTED.store(true, Ordering::Release);
}

pub(super) fn take_signal() -> bool {
    REQUESTED.swap(false, Ordering::AcqRel)
}

pub(super) fn install() {
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: signal_quit has the signal(3) signature, static lifetime and
        // only touches a lock-free atomic flag read on the existing UI tick.
        if unsafe { libc::signal(signal, signal_quit as *const () as libc::sighandler_t) }
            == libc::SIG_ERR
        {
            eprintln!("无法监听系统退出信号 {signal}");
        }
    }
    #[cfg(target_os = "macos")]
    install_appkit_callbacks();
}

#[cfg(target_os = "macos")]
fn install_appkit_callbacks() {
    use std::ffi::{c_char, c_void};
    type Id = *mut c_void;
    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Id;
        fn class_addMethod(
            class: Id,
            selector: Id,
            implementation: *const c_void,
            types: *const c_char,
        ) -> bool;
    }

    // Winit 0.30 supplies the delegate and implements applicationWillTerminate:
    // but has no applicationShouldTerminate:. Intercept only the missing method.
    // Cancel AppKit's synchronous termination and exit via Service::Shutdown.
    extern "C" fn should_terminate(_: Id, _: Id, _: Id) -> usize {
        super::request_quit();
        0 // NSTerminateCancel
    }

    // macOS BOOL is a signed char on Intel and a C bool on Apple Silicon.
    #[cfg(target_arch = "x86_64")]
    type ObjcBool = i8;
    #[cfg(target_arch = "aarch64")]
    type ObjcBool = bool;

    extern "C" fn should_reopen(_: Id, _: Id, _: Id, visible: ObjcBool) -> ObjcBool {
        if visible as u8 == 0 {
            super::request_show();
        }
        // Let AppKit bring an existing window forward. Otherwise the queued
        // request rebuilds it after this delegate callback returns.
        visible
    }

    // SAFETY: installed once from the UI thread after Slint registered winit's
    // class. On 64-bit macOS NSApplicationTerminateReply is NSUInteger (Q).
    let class = unsafe { objc_getClass(c"WinitApplicationDelegate".as_ptr()) };
    let installed = unsafe {
        !class.is_null()
            && class_addMethod(
                class,
                sel_registerName(c"applicationShouldTerminate:".as_ptr()),
                should_terminate as *const c_void,
                c"Q@:@".as_ptr(),
            )
    };
    if !installed {
        eprintln!("无法注册 macOS 退出回调，请使用设置中的退出程序。");
    }

    let encoding = if cfg!(target_arch = "x86_64") {
        c"c@:@c"
    } else {
        c"B@:@B"
    };
    // SAFETY: same delegate lifetime as above. The signature is BOOL(id, SEL,
    // NSApplication *, BOOL). Do not replace a future winit implementation.
    let installed = unsafe {
        !class.is_null()
            && class_addMethod(
                class,
                sel_registerName(c"applicationShouldHandleReopen:hasVisibleWindows:".as_ptr()),
                should_reopen as *const c_void,
                encoding.as_ptr(),
            )
    };
    if !installed {
        eprintln!("无法注册 macOS 重新打开回调，请从菜单栏显示主窗口。");
    }
}
