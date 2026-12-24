# fast-ui

Small widgets for the Fast desktop tools on Windows: buttons, scrollbar, a text field
frame, lists, a floating command list, cards, toasts and tooltips, in light, dark and
high contrast. Colours, fonts and sizes come from `fast-look`; high contrast uses the
system's colours.

State and layout are plain Rust. A widget takes an `Event`, returns what happened and
paints into a `Painter` as a list of shapes. Only the `d2d` module and the Windows half of `ime` call Windows.
`d2d` measures text and draws the shapes with Direct2D and DirectWrite.

## Examples

- Minimal: [`examples/minimal.rs`](examples/minimal.rs) (`cargo run -p fast-ui --example minimal`, any platform).
- Complete window: [`examples/gallery/window.rs`](examples/gallery/window.rs) (`--example gallery`, Windows).
  `--png out.png --theme light|dark|contrast --scale 1.5` draws every state to a picture.

## The caller's part

- Coordinates are DIPs (physical pixels / `dpi/96`). Use that factor as the `Painter` scale and `dpi` for the render
  target. Draw with `renderer.draw(&target, &shapes)` between `BeginDraw` and `EndDraw`.
- Mouse: `Move`, `Down`, `Up`, `Leave`, and `DoubleClick` (the window class needs `CS_DBLCLKS`). Keep the capture
  from press to release.
- Wheel: `Event::Wheel` is `GET_WHEEL_DELTA_WPARAM / 120`, positive towards the start as in Windows. Set each list's
  `wheel` to `d2d::wheel_step()`.
- Focus: keep one focus order (`next_focus`) and set each widget's `focus`. Buttons take Enter and Space only while
  focused. Offer a shortcut for a toast's action and call `take_action`.
- Timers: none inside. Wake at `wake(now)`, call `Toast::tick`, repaint. `d2d::notification_time()` feeds `set_stay`.
- Lists: call `update` when the data changes; `reset` first when the query changed. A list also notices stale data by
  itself, so `paint` takes `&mut self`.
- Command list: a click picks at once and the second half of a double click is swallowed. If you close the panel on a
  click, **swallow the remaining `DoubleClick` and `Up` of those clicks yourself**.
- Text field: put the EDIT control on `edit_rect()` while `editing()`, style it with `renderer.edit_style`. The field
  never needs the content: set `filled`, and optionally `shown` or `masked`.
- High contrast: `d2d::system_theme()`, again on `WM_SETTINGCHANGE` and `WM_SYSCOLORCHANGE`.
- Locale: `Renderer::new` takes the user's; `Renderer::with_locale` sets one.

- Rows: `Items::id` must be unique. Build a `Row` with `Row::new(..)` and its methods.
- Drawing: call `EndDraw` even when `renderer.draw` returns an error.

## Sensitive content

Only these stay out of the text cache: `Row::sensitive`, `Text::sensitive()`, `Field::shown`,
`Toast::show_sensitive` and `Tooltip::over_sensitive`. **Never put secrets in cards, buttons, labels, placeholders,
error texts, list guidance or a toast's action.** `Debug` output of types that carry content leaves it out.

For a password or the like:

- Do not hand it to this crate as text except while the user asked to see it. Use `filled` and `masked`.
- Give the EDIT control `ES_PASSWORD`. `EditStyle::apply` is for EDIT controls only.
- On locking: empty the EDIT and its undo buffer (`EM_EMPTYUNDOBUFFER`), set `shown` back to `None`, call
  `renderer.clear_cache()`, `toast.hide()` and `tooltip.hide()`.
- A held Enter sends `Key` again and again; filter repeats yourself.

Clearing drops references only; **it does not wipe memory**.

Outside text needs no preparation: bidirectional and control characters are drawn as visible marks and overlong text
ends in an ellipsis. Set `Row::middle` to keep the end of a file name in sight.

## Input methods

`ime` handles input methods for text the program draws itself (a system EDIT control needs none of this). Unlike the widgets, `ime` takes positions in client pixels, as in mouse messages, not DIPs; the process should be per monitor DPI aware.

```rust,ignore
use fast_ui::ime::{Event, Finish, Ime};
thread_local!(static IME: Ime = const { Ime::new() });   // one per window

// First in the window procedure, for every message:
if let Some(reply) = IME.with(|i| i.message(hwnd, msg, wparam, lparam)) {
    for event in reply.events {
        match event {
            Event::Started => {}
            Event::Updated(c) => { /* draw c.text at the caret: c.segments, c.cursor */ }
            Event::Committed(text) => { /* drop the composed text, insert this */ }
            Event::Cancelled => { /* drop the composed text */ }
            _ => {}
        }
    }
    return LRESULT(reply.result);
}

IME.with(|i| i.place(hwnd, caret_rect));   // after every drawing

// Before a shortcut, a click, SetFocus, another document or closing. Hold no borrow:
// the result arrives during the call and belongs to the document still shown.
let how = IME.with(|i| i.commit(hwnd));
if !IME.with(Ime::composing) { /* drop the composed text still shown */ }
if how == Finish::GivenUp { /* the result may come late, for this document */ }

// A password field takes the keyboard.
if !IME.with(|i| i.disable(hwnd)) { /* accept no input in the field */ }
/* drop the composed text still shown */
// And gives it up.
if !IME.with(|i| i.enable(hwnd)) { /* only typing without composing is left */ }
```

- Other messages, other `WM_IME_*` included, go to `DefWindowProc`; keep handling `WM_CHAR`.
- Create a system caret on `WM_SETFOCUS` and destroy it on `WM_KILLFOCUS`.
- While composing, ignore `VK_PROCESSKEY`. Do not wait for `WM_KILLFOCUS` to commit.
- `commit`, `cancel`, `disable`, `enable` and `place` can have messages sent to the window during the call.
- A result that cannot be read from the input method is lost.
- Secret fields must not use composition, as the input method may keep what was typed. Disabling applies to the whole window and does not cover the touch keyboard and its predictions, handwriting, the clipboard or programs that watch the keyboard.
- Not covered: reconversion, the Text Services Framework, text layout and clause boundaries.

The gallery has a small text area to try it.

## Limits

Known: a row with `middle` is measured many times per paint; a tooltip wider than a very narrow window can reach
past it; a disabled field that is `filled` without `shown` or `masked` looks empty; in a very narrow row the
extension of a middle-elided name is cut too.

No multiple selection, varying row heights, column headers, horizontal scrolling, trees or UI Automation, and no
detection of zero-width or look-alike characters. Also none of:
menus, toggles, check boxes, segmented controls, progress bars, animation, shadows, right-to-left layout.

Single line fields leave typing and input methods to the system EDIT control; `ime` serves text the program draws
itself, without reconversion, the Text Services Framework or clause boundaries.
