use gpui::{Context, MouseMoveEvent, Point, Render, Window, div, prelude::*, px, rgb};

pub struct InteractionDemo {
    title: &'static str,
    detail: &'static str,
    cursor_position: Option<Point<gpui::Pixels>>,
    button_hovered: bool,
    click_count: usize,
}

impl InteractionDemo {
    pub fn new(title: &'static str, detail: &'static str) -> Self {
        Self {
            title,
            detail,
            cursor_position: None,
            button_hovered: false,
            click_count: 0,
        }
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cursor_position = Some(event.position);
        cx.notify();
    }
}

impl Render for InteractionDemo {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cursor = self.cursor_position;

        div()
            .id("interaction-demo")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .rounded_xl()
            .bg(gpui::hsla(0.62, 0.55, 0.16, 0.94))
            .text_color(gpui::white())
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .child(div().text_lg().child(self.title))
            .child(div().text_sm().child(self.detail))
            .child(
                div()
                    .id("interaction-demo-button")
                    .px_4()
                    .py_2()
                    .rounded_md()
                    .bg(if self.button_hovered {
                        rgb(0x0ea5e9)
                    } else {
                        rgb(0x2563eb)
                    })
                    .hover(|style| style.bg(rgb(0x38bdf8)))
                    .on_hover(cx.listener(|this, hovered, _window, cx| {
                        this.button_hovered = *hovered;
                        cx.notify();
                    }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.click_count += 1;
                        cx.notify();
                    }))
                    .child("Hover and click"),
            )
            .child(format!("Clicks: {}", self.click_count))
            .child(if self.button_hovered {
                "Button state: hovered"
            } else {
                "Button state: not hovered"
            })
            .when_some(cursor, |panel, position| {
                let x = position.x;
                let y = position.y;
                panel
                    .child(
                        div()
                            .absolute()
                            .left(x - px(8.0))
                            .top(y - px(1.0))
                            .w(px(16.0))
                            .h(px(2.0))
                            .bg(rgb(0xffd60a)),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(x - px(1.0))
                            .top(y - px(8.0))
                            .w(px(2.0))
                            .h(px(16.0))
                            .bg(rgb(0xffd60a)),
                    )
            })
    }
}
