use std::rc::Rc;

use crate::{
    desktop::window_options,
    test,
    transition::wait_for_visibility,
    window::{CountRenders, open_with_options},
};
use async_process::Command;
use futures::{
    StreamExt,
    channel::{mpsc, oneshot},
};
use gpui::{
    AppContext, AsyncApp, Bounds, Render, WindowBounds, WindowHandle,
    WindowVisibility::{Hidden, Visible},
    point, px, size,
};
use libtest_mimic::Completion;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub(crate) fn x11_window<V: Render + 'static>(
    handle: WindowHandle<V>,
    cx: &mut AsyncApp,
) -> String {
    handle
        .update(cx, |_, window, _| {
            let RawWindowHandle::Xcb(raw) =
                HasWindowHandle::window_handle(window).unwrap().as_raw()
            else {
                panic!("expected an XCB window");
            };
            raw.window.to_string()
        })
        .unwrap()
}

#[test]
async fn x11_minimize_without_unmapping(cx: &mut AsyncApp) -> Completion {
    if !crate::runner::isolated_display(cx) || cx.update(|cx| cx.compositor_name()) != "X11" {
        return Completion::ignored_with("requires the isolated Xvfb display");
    }

    let handle = cx
        .open_window(window_options(), |_, cx| {
            cx.new(|_| CountRenders(Rc::default()))
        })
        .await
        .unwrap();
    wait_for_visibility(handle, Visible, cx).await;
    let id = x11_window(handle, cx);
    let (send, mut changes) = mpsc::unbounded();
    let _subscription = handle
        .update(cx, |_, window, _| {
            window.observe_window_visibility(move |state, _, _| {
                let _ = send.unbounded_send(state);
            })
        })
        .unwrap();

    // Simulate a compositing window manager that keeps minimized windows mapped.
    let set_state = async |args: &[&str]| {
        let status = Command::new("xprop")
            .args(["-id", &id, "-f", "_NET_WM_STATE", "32a"])
            .args(args)
            .status()
            .await
            .unwrap();
        assert!(status.success());
    };
    set_state(&["-set", "_NET_WM_STATE", "_NET_WM_STATE_HIDDEN"]).await;
    assert_eq!(changes.next().await, Some(Hidden));

    let (send, next_frame) = oneshot::channel();
    handle
        .update(cx, |view, window, _| {
            let renders = view.0.clone();
            window.on_next_frame(move |window, _| {
                let visibility = window.visibility();
                let before = renders.get();
                window.on_next_frame(move |_, _| {
                    let _ = send.send((visibility, before, renders.get()));
                });
            });
        })
        .unwrap();

    // Remapping sends Expose before the window manager clears the hidden state.
    let status = Command::new("xdotool")
        .args(["windowunmap", "--sync", &id, "windowmap", "--sync", &id])
        .status()
        .await
        .unwrap();
    assert!(status.success());

    // Wait for a later MapNotify on the same connection so GPUI processes
    // the Expose while still hidden. Keep the two windows apart.
    let bounds = Bounds::new(point(px(440.), px(40.)), size(px(80.), px(80.)));
    let mut options = window_options();
    options.window_bounds = Some(WindowBounds::Windowed(bounds));
    let other = open_with_options(options, cx).await;
    wait_for_visibility(other, Visible, cx).await;
    assert!(changes.try_recv().is_err(), "remapping ended minimization");

    set_state(&["-remove", "_NET_WM_STATE"]).await;
    assert_eq!(changes.next().await, Some(Visible));
    let (visibility, before, after) = next_frame.await.unwrap();
    assert_eq!(visibility, Visible, "received a frame while minimized");
    assert!(after > before, "did not repaint after a hidden Expose");
    Completion::Completed
}
