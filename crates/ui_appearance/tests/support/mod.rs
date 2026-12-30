use std::path::Path;

use gpui_kit::{
    AnyWindowHandle, App, AppContext, Context, Pixels, Render, TestAppContext, VisualTestContext,
    Window, base::Root, px, size, test::TestWindowExt,
};
use serde_json::{Map, Value};
use ui_appearance::Sizes;

pub fn open<V: Render>(
    file: &Path,
    width: Pixels,
    page: impl FnOnce(&mut Window, &mut Context<V>) -> V,
    cx: &mut TestAppContext,
) -> AnyWindowHandle {
    let sizes = Sizes {
        text: px(16.),
        code: px(12.5),
    };
    cx.update(gpui_kit::init);
    cx.update(|cx| ui_appearance::init(file.to_owned(), sizes, cx));
    let window = cx.open_window(size(width, px(900.)), |window, cx| {
        let page = cx.new(|cx| page(window, cx));
        Root::new(page, window, cx)
    });
    window.into()
}

pub fn act<R>(
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
    act: impl FnOnce(&mut Window, &mut App) -> R,
) -> R {
    cx.run_until_parked();
    let result = cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        act(window, cx)
    });
    cx.run_until_parked();
    result.unwrap()
}

/// What the window tells a screen reader.
pub fn heard(window: AnyWindowHandle, cx: &mut TestAppContext) -> Map<String, Value> {
    VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
    let tree = act(window, cx, |window, _| window.debug_a11y_tree_json());
    let mut tree: Value = serde_json::from_str(&tree.unwrap()).unwrap();
    let nodes = tree["nodes"].as_object_mut().unwrap();
    nodes
        .iter_mut()
        .map(|(id, node)| {
            let mut told = node["aria"].take();
            told["children"] = node["children"].take();
            (id.clone(), told)
        })
        .collect()
}
