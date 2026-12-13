//! Native address/link notifications. No periodic probing or GUI callbacks
//! on an OS notification thread. A bounded queue collapses interface churn.
use std::io;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub struct NetworkWatcher {
    subscription: Option<native::Subscription>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for NetworkWatcher {
    fn drop(&mut self) {
        drop(self.subscription.take());
        // A callback may have held the final strong reference to the service.
        if let Some(worker) = self.worker.take()
            && worker.thread().id() != thread::current().id()
        {
            let _ = worker.join();
        }
    }
}

pub fn watch(callback: impl Fn() + Send + Sync + 'static) -> io::Result<NetworkWatcher> {
    let (sender, receiver) = sync_channel(1);
    let subscription = native::subscribe(sender)?;
    let worker = thread::Builder::new()
        .name("drcom-link".into())
        .spawn(move || {
            while receiver.recv().is_ok() {
                // Coalesce one burst without letting a constant stream starve the callback.
                thread::sleep(Duration::from_millis(350));
                if receiver.try_recv() == Err(std::sync::mpsc::TryRecvError::Disconnected) {
                    break;
                }
                callback();
            }
        })?;
    Ok(NetworkWatcher {
        subscription: Some(subscription),
        worker: Some(worker),
    })
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::{
        collections::HashMap,
        ffi::c_void,
        ptr::null_mut,
        sync::{
            LazyLock, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
    };
    use windows_sys::Win32::{
        NetworkManagement::IpHelper::{
            CancelMibChangeNotify2, MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE,
            MIB_UNICASTIPADDRESS_ROW, NotifyIpInterfaceChange, NotifyUnicastIpAddressChange,
        },
        Networking::WinSock::AF_INET,
        System::Power::{
            DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, PowerRegisterSuspendResumeNotification,
            PowerUnregisterSuspendResumeNotification,
        },
        UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC},
    };

    // Only a monotonically assigned token is passed to Windows. Late callbacks
    // cannot dereference a dropped Rust object, even if unregister fails.
    static QUEUES: LazyLock<Mutex<HashMap<usize, SyncSender<()>>>> =
        LazyLock::new(Default::default);
    static NEXT: AtomicUsize = AtomicUsize::new(1);

    fn signal(context: *const c_void) {
        if let Ok(queues) = QUEUES.lock()
            && let Some(queue) = queues.get(&(context as usize))
        {
            let _ = queue.try_send(());
        }
    }
    unsafe extern "system" fn address(
        context: *const c_void,
        _: *const MIB_UNICASTIPADDRESS_ROW,
        _: MIB_NOTIFICATION_TYPE,
    ) {
        signal(context);
    }
    unsafe extern "system" fn link(
        context: *const c_void,
        _: *const MIB_IPINTERFACE_ROW,
        _: MIB_NOTIFICATION_TYPE,
    ) {
        signal(context);
    }
    unsafe extern "system" fn power(context: *const c_void, kind: u32, _: *const c_void) -> u32 {
        if kind == PBT_APMRESUMEAUTOMATIC {
            signal(context);
        }
        0
    }

    pub(super) struct Subscription {
        token: usize,
        handles: Vec<usize>,
        power: Option<isize>,
    }
    pub(super) fn subscribe(sender: SyncSender<()>) -> io::Result<Subscription> {
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        QUEUES
            .lock()
            .map_err(|_| io::Error::other("network notification registry"))?
            .insert(token, sender);
        let mut result = Subscription {
            token,
            handles: Vec::new(),
            power: None,
        };
        let mut handle = null_mut();
        let context = token as *mut c_void;
        // SAFETY: Windows stores an opaque integer token. Each successful
        // registration is owned by result and cancelled on drop.
        unsafe {
            let status =
                NotifyUnicastIpAddressChange(AF_INET, Some(address), context, 0, &mut handle);
            if status != 0 {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            result.handles.push(handle as usize);
            if NotifyIpInterfaceChange(AF_INET, Some(link), context, 0, &mut handle) == 0 {
                result.handles.push(handle as usize);
            }
            let mut params = DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
                Callback: Some(power),
                Context: context,
            };
            if PowerRegisterSuspendResumeNotification(
                DEVICE_NOTIFY_CALLBACK,
                (&raw mut params).cast(),
                &mut handle,
            ) == 0
            {
                result.power = Some(handle as isize);
            }
        }
        Ok(result)
    }
    impl Drop for Subscription {
        fn drop(&mut self) {
            QUEUES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.token);
            // SAFETY: handles were obtained from the matching register calls.
            unsafe {
                for &h in &self.handles {
                    CancelMibChangeNotify2(h as *mut c_void);
                }
                if let Some(h) = self.power {
                    PowerUnregisterSuspendResumeNotification(h);
                }
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod native {
    use super::*;
    use std::os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    };

    pub(super) struct Subscription {
        cancel: UnixStream,
        reader: Option<JoinHandle<()>>,
    }

    impl Drop for Subscription {
        fn drop(&mut self) {
            let _ = self.cancel.shutdown(std::net::Shutdown::Both);
            if let Some(reader) = self.reader.take() {
                let _ = reader.join();
            }
        }
    }

    fn route_socket() -> io::Result<OwnedFd> {
        #[cfg(target_os = "linux")]
        let fd = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                libc::NETLINK_ROUTE,
            )
        };
        #[cfg(target_os = "macos")]
        let fd = unsafe { libc::socket(libc::PF_ROUTE, libc::SOCK_RAW, 0) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: socket() returned a new, sole-owned descriptor.
        let socket = unsafe { OwnedFd::from_raw_fd(fd) };
        #[cfg(target_os = "linux")]
        unsafe {
            let mut binding: libc::sockaddr_nl = std::mem::zeroed();
            binding.nl_family = libc::AF_NETLINK as _;
            binding.nl_groups = (libc::RTMGRP_LINK | libc::RTMGRP_IPV4_IFADDR) as _;
            if libc::bind(
                fd,
                (&raw const binding).cast(),
                std::mem::size_of_val(&binding) as _,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        #[cfg(target_os = "macos")]
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(socket)
    }

    pub(super) fn subscribe(sender: SyncSender<()>) -> io::Result<Subscription> {
        let socket = route_socket()?;
        let (cancel, exit) = UnixStream::pair()?;
        let reader = thread::Builder::new()
            .name("drcom-route".into())
            .spawn(move || {
                let mut fds = [socket.as_raw_fd(), exit.as_raw_fd()].map(|fd| libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                });
                let mut packet = [0u8; 8192];
                loop {
                    // SAFETY: the worker owns the two descriptors until it returns.
                    if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) } < 0 {
                        if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    if fds[1].revents != 0 || fds[0].revents & libc::POLLIN == 0 {
                        break;
                    }
                    let count = unsafe {
                        libc::recv(fds[0].fd, packet.as_mut_ptr().cast(), packet.len(), 0)
                    };
                    if count <= 0 {
                        break;
                    }
                    #[cfg(target_os = "macos")]
                    if count < 4
                        || !matches!(
                            packet[3] as i32,
                            libc::RTM_NEWADDR | libc::RTM_DELADDR | libc::RTM_IFINFO
                        )
                    {
                        continue;
                    }
                    let _ = sender.try_send(());
                }
            })?;
        Ok(Subscription {
            cancel,
            reader: Some(reader),
        })
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod native {
    use super::*;
    pub(super) struct Subscription;
    pub(super) fn subscribe(_: SyncSender<()>) -> io::Result<Subscription> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
