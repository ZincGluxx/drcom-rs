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
    install_appkit_quit();
}

#[cfg(target_os = "macos")]
fn install_appkit_quit() {
    use std::ffi::{c_char, c_void};
    type Id = *mut c_void;
    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Id;
        fn class_addMethod(
            class: Id,
            selector: Id,
            implementation: extern "C" fn(Id, Id, Id) -> usize,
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

    // SAFETY: installed once from the UI thread after Slint registered winit's
    // class. On 64-bit macOS NSApplicationTerminateReply is NSUInteger (Q).
    let installed = unsafe {
        let class = objc_getClass(c"WinitApplicationDelegate".as_ptr());
        !class.is_null()
            && class_addMethod(
                class,
                sel_registerName(c"applicationShouldTerminate:".as_ptr()),
                should_terminate,
                c"Q@:@".as_ptr(),
            )
    };
    if !installed {
        eprintln!("无法注册 macOS 退出回调，请使用设置中的退出程序。");
    }
}
