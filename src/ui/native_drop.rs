//! Windows OLE file drops intentionally belong to the active pack dialog.
//! Winit's unconditional COPY drop target is disabled for this window; this
//! adapter returns DROPEFFECT_NONE unless a single .mrpack may be accepted.
use eframe::egui;
use std::path::{Component, Path, PathBuf};

#[derive(Default)]
struct DropModel {
    enabled: bool,
    incoming: Option<PathBuf>,
    hovering: bool,
    pending: Option<PathBuf>,
}

fn pack_path(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
        && path
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| x.eq_ignore_ascii_case("mrpack"))
}

impl DropModel {
    fn gate(&mut self, enabled: bool) {
        self.enabled = enabled && self.pending.is_none();
        if !enabled {
            self.incoming = None;
            self.hovering = false;
            self.pending = None;
        }
    }

    fn enter(&mut self, path: Option<PathBuf>, copy_offered: bool) -> bool {
        self.incoming = path.filter(|p| self.enabled && copy_offered && pack_path(p));
        self.over(copy_offered)
    }

    fn over(&mut self, copy_offered: bool) -> bool {
        self.hovering = self.enabled && self.incoming.is_some() && copy_offered;
        self.hovering
    }

    fn leave(&mut self) {
        self.incoming = None;
        self.hovering = false;
    }

    fn finish(&mut self, path: Option<PathBuf>, copy_offered: bool) -> bool {
        let accepted = self.enabled
            && self.pending.is_none()
            && copy_offered
            && path.as_deref().is_some_and(pack_path)
            && path == self.incoming;
        self.leave();
        if accepted {
            self.pending = path;
            // Do not accept another drop before the frame has consumed this
            // one and the app has entered archive preview or rejected it.
            self.enabled = false;
        }
        accepted
    }

    fn collect(&mut self, enabled_now: bool) -> (Option<PathBuf>, Option<PathBuf>) {
        if !enabled_now {
            self.gate(false);
            return (None, None);
        }
        let pending = self.pending.take();
        let hover = self.hovering.then(|| self.incoming.clone()).flatten();
        self.enabled = pending.is_none();
        (hover, pending)
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::{
        ffi::OsString,
        os::windows::ffi::OsStringExt,
        panic::{AssertUnwindSafe, catch_unwind},
        sync::{Arc, Mutex},
    };
    use windows::{
        Win32::{
            Foundation::{HWND, POINTL},
            System::{
                Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL},
                Ole::{
                    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget,
                    IDropTarget_Impl, OleInitialize, OleUninitialize, RegisterDragDrop,
                    ReleaseStgMedium, RevokeDragDrop,
                },
                SystemServices::MODIFIERKEYS_FLAGS,
                Threading::GetCurrentThreadId,
            },
            UI::{
                Shell::{DragQueryFileW, HDROP},
                WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow},
            },
        },
        core::{Ref, implement},
    };

    // The apartment and registration live on the native GUI thread.
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { OleUninitialize() };
        }
    }
    struct Registration {
        hwnd: HWND,
        thread_id: u32,
        _target: IDropTarget,
        _apartment: Apartment,
    }
    impl Drop for Registration {
        fn drop(&mut self) {
            // Winit may already have revoked this HWND in WM_DESTROY.
            // Never revoke an unrelated/recycled window or from another thread.
            unsafe {
                if GetCurrentThreadId() == self.thread_id
                    && IsWindow(Some(self.hwnd)).as_bool()
                    && GetWindowThreadProcessId(self.hwnd, None) == self.thread_id
                {
                    let _ = RevokeDragDrop(self.hwnd);
                }
            }
        }
    }

    struct Medium(windows::Win32::System::Com::STGMEDIUM);
    impl Drop for Medium {
        fn drop(&mut self) {
            unsafe { ReleaseStgMedium(&mut self.0) };
        }
    }

    /// Query only CF_HDROP, no stream execution or file contents. The archive
    /// is read/validated by the existing asynchronous importer after a real drop.
    fn single_file(data: &IDataObject) -> Option<PathBuf> {
        let format = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        let medium = Medium(unsafe { data.GetData(&format) }.ok()?);
        if medium.0.tymed != TYMED_HGLOBAL.0 as u32 {
            return None;
        }
        let hdrop = HDROP(unsafe { medium.0.u.hGlobal.0 });
        if hdrop.is_invalid() || unsafe { DragQueryFileW(hdrop, u32::MAX, None) } != 1 {
            return None;
        }
        let len = unsafe { DragQueryFileW(hdrop, 0, None) } as usize;
        // Windows wide paths cannot legitimately exceed this limit.
        if len == 0 || len > 32767 {
            return None;
        }
        let mut units = vec![0u16; len + 1];
        let written = unsafe { DragQueryFileW(hdrop, 0, Some(&mut units)) } as usize;
        if written != len || units[len] != 0 || units[..len].contains(&0) {
            return None;
        }
        let path = PathBuf::from(OsString::from_wide(&units[..len]));
        pack_path(&path).then_some(path)
    }

    #[implement(IDropTarget)]
    struct NativeTarget {
        model: Arc<Mutex<DropModel>>,
        ctx: egui::Context,
    }

    // OLE supplies a writable pointer to the offered effects for each call.
    // Return COPY only when the source offers it and we accept. Never MOVE.
    fn answer(effect: *mut DROPEFFECT, decide: impl FnOnce(bool) -> bool) {
        let Some(effect) = (unsafe { effect.as_mut() }) else {
            return;
        };
        let offered = effect.contains(DROPEFFECT_COPY);
        *effect = DROPEFFECT_NONE; // Fail closed even if the callback panics.
        if catch_unwind(AssertUnwindSafe(|| decide(offered))).unwrap_or(false) {
            *effect = DROPEFFECT_COPY;
        }
    }

    impl IDropTarget_Impl for NativeTarget_Impl {
        fn DragEnter(
            &self,
            data: Ref<'_, IDataObject>,
            _keys: MODIFIERKEYS_FLAGS,
            _point: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            answer(effect, |copy| {
                // Do not ask Explorer for any file paths over Home/other dialogs.
                let enabled = {
                    let mut model = self.model.lock().unwrap_or_else(|e| e.into_inner());
                    model.leave();
                    model.enabled
                };
                let path = if enabled && copy {
                    data.as_ref().and_then(single_file)
                } else {
                    None
                };
                let accepted = self
                    .model
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .enter(path, copy);
                self.ctx.request_repaint();
                accepted
            });
            Ok(())
        }

        fn DragOver(
            &self,
            _keys: MODIFIERKEYS_FLAGS,
            _point: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            answer(effect, |copy| {
                let (accepted, changed) = {
                    let mut model = self.model.lock().unwrap_or_else(|e| e.into_inner());
                    let previous = model.hovering;
                    let accepted = model.over(copy);
                    (accepted, previous != model.hovering)
                };
                if changed {
                    self.ctx.request_repaint();
                }
                accepted
            });
            Ok(())
        }

        fn DragLeave(&self) -> windows::core::Result<()> {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                self.model.lock().unwrap_or_else(|e| e.into_inner()).leave();
                self.ctx.request_repaint();
            }));
            Ok(())
        }

        fn Drop(
            &self,
            data: Ref<'_, IDataObject>,
            _keys: MODIFIERKEYS_FLAGS,
            _point: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            answer(effect, |copy| {
                let may_accept = {
                    let model = self.model.lock().unwrap_or_else(|e| e.into_inner());
                    model.enabled && model.incoming.is_some() && copy
                };
                let path = if may_accept {
                    data.as_ref().and_then(single_file)
                } else {
                    None
                };
                let accepted = self
                    .model
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .finish(path, copy);
                self.ctx.request_repaint();
                accepted
            });
            Ok(())
        }
    }

    #[derive(Default)]
    pub(in crate::ui) struct Bridge {
        model: Arc<Mutex<DropModel>>,
        registration: Option<Registration>,
    }

    impl Bridge {
        pub(in crate::ui) fn install(cc: &eframe::CreationContext<'_>) -> anyhow::Result<Self> {
            let handle = cc.window_handle()?;
            let RawWindowHandle::Win32(handle) = handle.as_raw() else {
                anyhow::bail!("Native file drops require a Windows HWND");
            };
            let hwnd = HWND(handle.hwnd.get() as *mut _);
            let thread_id = unsafe { GetCurrentThreadId() };
            // Winit drag-and-drop was disabled through ViewportBuilder. We own
            // the only IDropTarget registration for this FTX root window.
            unsafe { OleInitialize(None)? };
            let apartment = Apartment;
            let model = Arc::new(Mutex::new(DropModel::default()));
            let target: IDropTarget = NativeTarget {
                model: model.clone(),
                ctx: cc.egui_ctx.clone(),
            }
            .into();
            unsafe { RegisterDragDrop(hwnd, &target)? };
            let registration = Registration {
                hwnd,
                thread_id,
                _target: target,
                _apartment: apartment,
            };
            Ok(Self {
                model,
                registration: Some(registration),
            })
        }

        pub(in crate::ui) fn gate(&self, enabled: bool) {
            if self.registration.is_some() {
                self.model
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .gate(enabled);
            }
        }

        pub(in crate::ui) fn sync_input(&self, ctx: &egui::Context, enabled: bool) {
            if self.registration.is_none() {
                return;
            }
            let (hover, drop) = self
                .model
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .collect(enabled);
            ctx.input_mut(|input| {
                input.raw.hovered_files.clear();
                input.raw.dropped_files.clear();
                if let Some(path) = hover {
                    input.raw.hovered_files.push(egui::HoveredFile {
                        path: Some(path),
                        ..Default::default()
                    });
                }
                if let Some(path) = drop {
                    input.raw.dropped_files.push(egui::DroppedFile {
                        path: Some(path),
                        ..Default::default()
                    });
                }
            });
        }
    }

    impl Drop for Bridge {
        fn drop(&mut self) {
            self.gate(false);
            // Registration's COM reference is dropped before Apartment.
            drop(self.registration.take());
        }
    }

    #[cfg(test)]
    mod native_tests {
        use super::*;
        use std::os::windows::ffi::OsStrExt;
        use windows::{
            Win32::{
                System::Com::IBindCtx,
                UI::{
                    Shell::{
                        BHID_DataObject, IShellItem, IShellItemArray, SHCreateItemFromParsingName,
                        SHCreateShellItemArrayFromShellItem,
                    },
                    WindowsAndMessaging::{
                        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
                    },
                },
            },
            core::{PCWSTR, w},
        };

        struct HiddenWindow(HWND);
        impl Drop for HiddenWindow {
            fn drop(&mut self) {
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }
        struct Revoker(HWND);
        impl Drop for Revoker {
            fn drop(&mut self) {
                let _ = unsafe { RevokeDragDrop(self.0) };
            }
        }

        // Actual shell-created CF_HDROP data, not an injected egui event.
        fn shell_file(path: &Path) -> windows::core::Result<IDataObject> {
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            unsafe {
                let item: IShellItem =
                    SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>)?;
                let array: IShellItemArray = SHCreateShellItemArrayFromShellItem(&item)?;
                array.BindToHandler(None::<&IBindCtx>, &BHID_DataObject)
            }
        }

        #[test]
        fn native_ole_shell_data_returns_no_copy_on_home_and_copy_only_in_pack_dialog() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("fixture.mrpack");
            let wrong = tmp.path().join("not-a-pack.txt");
            std::fs::write(&path, b"test fixture").unwrap();
            std::fs::write(&wrong, b"test fixture").unwrap();
            unsafe { OleInitialize(None).unwrap() };
            let _apartment = Apartment;
            let source = shell_file(&path).unwrap();
            let invalid_source = shell_file(&wrong).unwrap();
            assert_eq!(single_file(&source).as_deref(), Some(path.as_path()));
            assert!(single_file(&invalid_source).is_none());

            // Register the real implementation with native OLE on a private
            // invisible window. No unrelated desktop windows or cursor input.
            let window = HiddenWindow(unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!("FTX drop protocol QA"),
                    WS_POPUP,
                    0,
                    0,
                    8,
                    8,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            });
            let model = Arc::new(Mutex::new(DropModel::default()));
            let target: IDropTarget = NativeTarget {
                model: model.clone(),
                ctx: egui::Context::default(),
            }
            .into();
            unsafe { RegisterDragDrop(window.0, &target).unwrap() };
            let _revoke = Revoker(window.0);
            let key = MODIFIERKEYS_FLAGS(0);
            let point = POINTL { x: 0, y: 0 };
            let mut effect = DROPEFFECT_COPY;
            unsafe { target.DragEnter(&source, key, point, &mut effect).unwrap() };
            assert_eq!(effect.0, DROPEFFECT_NONE.0); // Home
            effect = DROPEFFECT_COPY;
            unsafe { target.Drop(&source, key, point, &mut effect).unwrap() };
            assert_eq!(effect.0, DROPEFFECT_NONE.0);
            assert_eq!(model.lock().unwrap().collect(false), (None, None));

            model.lock().unwrap().gate(true);
            effect = DROPEFFECT_COPY;
            unsafe {
                target
                    .DragEnter(&invalid_source, key, point, &mut effect)
                    .unwrap()
            };
            assert_eq!(effect.0, DROPEFFECT_NONE.0);
            unsafe { target.DragLeave().unwrap() };
            effect = DROPEFFECT_COPY | windows::Win32::System::Ole::DROPEFFECT_MOVE;
            unsafe { target.DragEnter(&source, key, point, &mut effect).unwrap() };
            assert_eq!(effect.0, DROPEFFECT_COPY.0); // active pack dialog
            effect = DROPEFFECT_COPY;
            unsafe { target.DragOver(key, point, &mut effect).unwrap() };
            assert_eq!(effect.0, DROPEFFECT_COPY.0);
            effect = DROPEFFECT_COPY;
            unsafe { target.Drop(&source, key, point, &mut effect).unwrap() };
            assert_eq!(effect.0, DROPEFFECT_COPY.0);
            assert_eq!(model.lock().unwrap().collect(true), (None, Some(path)));
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;
    #[derive(Default)]
    pub(in crate::ui) struct Bridge;
    impl Bridge {
        pub(in crate::ui) fn gate(&self, _: bool) {}
        pub(in crate::ui) fn sync_input(&self, _: &egui::Context, _: bool) {}
    }
}

pub(super) use platform::Bridge;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_home_refuses_copy_and_pack_modal_accepts_one_mrpack_only() {
        let file = std::env::temp_dir().join("test.MrPaCk");
        let wrong = std::env::temp_dir().join("other.zip");
        let mut model = DropModel::default();
        assert!(!model.enter(Some(file.clone()), true));
        assert!(!model.over(true));
        assert!(!model.finish(Some(file.clone()), true));
        assert_eq!(model.collect(false), (None, None));

        model.gate(true);
        assert!(!model.enter(Some(wrong), true));
        assert!(!model.enter(None, true)); // multiple files or other OLE formats
        assert!(!model.enter(Some(file.clone()), false)); // MOVE only
        assert!(!model.over(true));
        model.leave();
        assert!(model.enter(Some(file.clone()), true));
        assert_eq!(model.collect(true).0, Some(file.clone()));
        model.gate(false);
        assert!(!model.finish(Some(file.clone()), true)); // modal closed mid-drag
        model.gate(true);
        assert!(model.enter(Some(file.clone()), true));
        assert!(model.finish(Some(file.clone()), true));
        assert!(!model.enter(Some(file.clone()), true)); // one event, no double drop
        assert_eq!(model.collect(true), (None, Some(file)));
        assert_eq!(model.collect(true), (None, None));
    }
}
