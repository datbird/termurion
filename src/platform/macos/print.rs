//! macOS printing for Shell > Print and Page Setup via AppKit (`NSPageLayout` and `NSPrintOperation`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{define_class, msg_send, sel, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing, NSBezierPath, NSButton, NSColor, NSControlStateValueOff, NSControlStateValueOn, NSFont, NSFontAttributeName,
    NSFontManager, NSFontTraitMask, NSForegroundColorAttributeName, NSModalResponseOK, NSPageLayout, NSPaperOrientation, NSPrintInfo,
    NSPrintOperation, NSPrintPanelAccessorizing, NSPrintPanelAccessorySummaryItemDescriptionKey, NSPrintPanelAccessorySummaryItemNameKey,
    NSPrintPanelAccessorySummaryKey, NSPrintPanelOptions, NSPrintingPaginationMode, NSRectFill, NSStringDrawing, NSUnderlineStyle,
    NSUnderlineStyleAttributeName, NSView, NSViewController,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSBundle, NSCopying, NSDictionary, NSInteger, NSNumber, NSObjectNSKeyValueObserverNotification,
    NSPoint, NSRange, NSRangePointer, NSRect, NSSet, NSSize, NSString,
};

use super::super::print::{BLACK_AND_WHITE_LABEL, PAGE_TITLE};
use crate::styled_copy::Row;

const DEFAULT_MARGIN_PT: f64 = 36.0;
const LETTER_WIDTH_PT: f64 = 612.0;
const LETTER_HEIGHT_PT: f64 = 792.0;

/// Paper size, margins (in points), and orientation chosen in Page Setup, kept while Termurion runs.
#[derive(Clone, Debug, PartialEq)]
pub struct Setup {
    pub width_pt: f64,
    pub height_pt: f64,
    pub left: f64,
    pub right: f64,
    pub top: f64,
    pub bottom: f64,
    pub landscape: bool,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            width_pt: LETTER_WIDTH_PT,
            height_pt: LETTER_HEIGHT_PT,
            left: DEFAULT_MARGIN_PT,
            right: DEFAULT_MARGIN_PT,
            top: DEFAULT_MARGIN_PT,
            bottom: DEFAULT_MARGIN_PT,
            landscape: false,
        }
    }
}

impl Setup {
    /// Paper dimensions in points for the configured orientation.
    pub fn effective_paper_size(&self) -> (f64, f64) {
        let w = self.width_pt.max(1.0);
        let h = self.height_pt.max(1.0);
        if self.landscape {
            (w.max(h), w.min(h))
        } else {
            (w.min(h), w.max(h))
        }
    }

    /// Printable area `(width, height)` in points after subtracting margins.
    pub fn printable_size(&self) -> (f32, f32) {
        let (w, h) = self.effective_paper_size();
        let pw = (w - self.left.max(0.0) - self.right.max(0.0)).max(1.0);
        let ph = (h - self.top.max(0.0) - self.bottom.max(0.0)).max(1.0);
        (pw as f32, ph as f32)
    }

    fn apply_to_ns(&self, info: &NSPrintInfo) {
        let (w, h) = self.effective_paper_size();
        let orient = if self.landscape { NSPaperOrientation::Landscape } else { NSPaperOrientation::Portrait };
        info.setOrientation(orient);
        info.setPaperSize(NSSize::new(w, h));
        info.setLeftMargin(self.left);
        info.setRightMargin(self.right);
        info.setTopMargin(self.top);
        info.setBottomMargin(self.bottom);
    }

    fn sync_from_ns(&mut self, info: &NSPrintInfo) {
        let sz = info.paperSize();
        self.width_pt = sz.width;
        self.height_pt = sz.height;
        self.landscape = info.orientation() == NSPaperOrientation::Landscape;
        self.left = info.leftMargin();
        self.right = info.rightMargin();
        self.top = info.topMargin();
        self.bottom = info.bottomMargin();
    }
}

fn make_print_info(setup: &Setup) -> Retained<NSPrintInfo> {
    let info = NSPrintInfo::sharedPrintInfo().copy();
    setup.apply_to_ns(&info);
    info.setHorizontalPagination(NSPrintingPaginationMode::Clip);
    info.setVerticalPagination(NSPrintingPaginationMode::Automatic);
    info.setHorizontallyCentered(false);
    info.setVerticallyCentered(false);
    info
}

fn printable_size_of(info: &NSPrintInfo) -> (f64, f64) {
    let sz = info.paperSize();
    let w = (sz.width - info.leftMargin().max(0.0) - info.rightMargin().max(0.0)).max(1.0);
    let h = (sz.height - info.topMargin().max(0.0) - info.bottomMargin().max(0.0)).max(1.0);
    (w, h)
}

/// Computes pagination and scale for `rows` of `cols` columns inside `page` points.
pub fn compute_print_layout(rows: usize, cols: usize, cell: (f32, f32), page: (f32, f32)) -> crate::print::Layout {
    crate::print::layout(rows, cols.max(1), cell, (page.0.max(1.0), page.1.max(1.0)))
}

fn make_font(family: &str, size_pt: f64, bold: bool, italic: bool, mtm: MainThreadMarker) -> Retained<NSFont> {
    let name = NSString::from_str(family);
    let mut font = NSFont::fontWithName_size(&name, size_pt)
        .or_else(|| NSFont::userFixedPitchFontOfSize(size_pt))
        .unwrap_or_else(|| NSFont::systemFontOfSize(size_pt));
    let mgr = NSFontManager::sharedFontManager(mtm);
    if bold {
        font = mgr.convertFont_toHaveTrait(&font, NSFontTraitMask::BoldFontMask);
    }
    if italic {
        font = mgr.convertFont_toHaveTrait(&font, NSFontTraitMask::ItalicFontMask);
    }
    font
}

fn measure_cell(font: &NSFont) -> (f32, f32) {
    let keys: [&NSAttributedStringKey; 1] = unsafe { [NSFontAttributeName] };
    let font_obj: &AnyObject = font.as_ref();
    let attrs = NSDictionary::from_slices(&keys, &[font_obj]);
    let sample = NSString::from_str("MMMMMMMMMM");
    let sz = unsafe { sample.sizeWithAttributes(Some(&attrs)) };
    let cw = (sz.width / 10.0).max(1.0);
    let ch = (font.ascender() - font.descender() + font.leading()).max(sz.height).max(1.0);
    (cw as f32, ch as f32)
}

#[derive(Clone)]
struct CachedLayout {
    page_w: f64,
    page_h: f64,
    layout: crate::print::Layout,
    base_cell: (f32, f32),
}

struct PrintViewIvars {
    rows: Vec<Row>,
    cols: usize,
    family: String,
    size_pt: f32,
    bw: Rc<Cell<bool>>,
    cache: RefCell<CachedLayout>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PrintViewIvars]
    struct PrintView;

    impl PrintView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(knowsPageRange:))]
        fn knows_page_range(&self, range: NSRangePointer) -> bool {
            if let Some(mtm) = MainThreadMarker::new() {
                if let Some(op) = NSPrintOperation::currentOperation(mtm) {
                    let info = op.printInfo();
                    let (pw, ph) = printable_size_of(&info);
                    self.recompute_if_needed(pw, ph);
                }
            }
            let page_count = self.page_count();
            if !range.is_null() {
                unsafe {
                    *range = NSRange::new(1, page_count);
                }
            }
            true
        }

        #[unsafe(method(rectForPage:))]
        fn rect_for_page(&self, page: NSInteger) -> NSRect {
            let c = self.ivars().cache.borrow();
            let count = c.layout.pages.len().max(1) as isize;
            let idx = (page - 1).clamp(0, count - 1) as f64;
            NSRect::new(NSPoint::new(0.0, idx * c.page_h), NSSize::new(c.page_w, c.page_h))
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty_rect: NSRect) {
            NSColor::whiteColor().setFill();
            NSRectFill(dirty_rect);

            let Some(mtm) = MainThreadMarker::new() else { return };
            if dirty_rect.size.height <= 0.0 || dirty_rect.size.width <= 0.0 {
                return;
            }
            let ivars = self.ivars();
            let cache = ivars.cache.borrow().clone();
            if cache.layout.pages.is_empty() {
                return;
            }
            let bw = ivars.bw.get();
            let scale = cache.layout.scale as f64;
            let cw = cache.base_cell.0 as f64 * scale;
            let row_h = cache.base_cell.1 as f64 * scale;
            let font_pt = (ivars.size_pt as f64 * scale).max(0.5);

            let mut fonts: [Option<Retained<NSFont>>; 4] = [None, None, None, None];
            let mut get_font = |bold: bool, italic: bool| -> Retained<NSFont> {
                let idx = usize::from(bold) + usize::from(italic) * 2;
                if let Some(f) = &fonts[idx] {
                    return f.clone();
                }
                let f = make_font(&ivars.family, font_pt, bold, italic, mtm);
                fonts[idx] = Some(f.clone());
                f
            };

            let dirty_top = dirty_rect.origin.y;
            let dirty_bottom = dirty_rect.origin.y + dirty_rect.size.height;

            for (page_idx, range) in cache.layout.pages.iter().enumerate() {
                let page_y = page_idx as f64 * cache.page_h;
                if page_y + cache.page_h <= dirty_top || page_y >= dirty_bottom {
                    continue;
                }
                for (line_idx, row) in ivars.rows[range.clone()].iter().enumerate() {
                    let y = page_y + line_idx as f64 * row_h;
                    if y + row_h <= dirty_top || y >= dirty_bottom {
                        continue;
                    }
                    let mut col = 0usize;
                    for run in &row.runs {
                        let cells: usize = run.text.chars().map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)).sum();
                        let x = col as f64 * cw;
                        let run_w = cells as f64 * cw;
                        if !bw && (run.bg.r, run.bg.g, run.bg.b) != (255, 255, 255) && run_w > 0.0 {
                            let bg = NSColor::colorWithSRGBRed_green_blue_alpha(
                                run.bg.r as f64 / 255.0,
                                run.bg.g as f64 / 255.0,
                                run.bg.b as f64 / 255.0,
                                1.0,
                            );
                            bg.setFill();
                            NSBezierPath::fillRect(NSRect::new(NSPoint::new(x, y), NSSize::new(run_w, row_h)));
                        }
                        if !run.text.is_empty() {
                            let font = get_font(run.bold, run.italic);
                            let fg = if bw {
                                NSColor::blackColor()
                            } else {
                                NSColor::colorWithSRGBRed_green_blue_alpha(
                                    run.fg.r as f64 / 255.0,
                                    run.fg.g as f64 / 255.0,
                                    run.fg.b as f64 / 255.0,
                                    1.0,
                                )
                            };
                            let text_ns = NSString::from_str(&run.text);
                            let underline = run.underline || run.link.is_some();
                            let attr_str = if underline {
                                let keys: [&NSAttributedStringKey; 3] = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName, NSUnderlineStyleAttributeName] };
                                let font_obj: &AnyObject = font.as_ref();
                                let fg_obj: &AnyObject = fg.as_ref();
                                let ul_num = NSNumber::numberWithInteger(NSUnderlineStyle::Single.0);
                                let ul_obj: &AnyObject = ul_num.as_ref();
                                let attrs = NSDictionary::from_slices(&keys, &[font_obj, fg_obj, ul_obj]);
                                unsafe { NSAttributedString::initWithString_attributes(NSAttributedString::alloc(), &text_ns, Some(&attrs)) }
                            } else {
                                let keys: [&NSAttributedStringKey; 2] = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
                                let font_obj: &AnyObject = font.as_ref();
                                let fg_obj: &AnyObject = fg.as_ref();
                                let attrs = NSDictionary::from_slices(&keys, &[font_obj, fg_obj]);
                                unsafe { NSAttributedString::initWithString_attributes(NSAttributedString::alloc(), &text_ns, Some(&attrs)) }
                            };
                            attr_str.drawAtPoint(NSPoint::new(x, y));
                        }
                        col += cells;
                    }
                }
            }
        }
    }
);

impl PrintView {
    fn new(mtm: MainThreadMarker, rows: Vec<Row>, cols: usize, family: String, size_pt: f32, bw: Rc<Cell<bool>>, page: (f64, f64)) -> Retained<Self> {
        let base_font = make_font(&family, size_pt.max(1.0) as f64, false, false, mtm);
        let base_cell = measure_cell(&base_font);
        let layout = compute_print_layout(rows.len(), cols, base_cell, (page.0 as f32, page.1 as f32));
        let pages = layout.pages.len().max(1);
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(page.0, page.1 * pages as f64));
        let ivars = PrintViewIvars {
            rows,
            cols,
            family,
            size_pt: size_pt.max(1.0),
            bw,
            cache: RefCell::new(CachedLayout {
                page_w: page.0,
                page_h: page.1,
                layout,
                base_cell,
            }),
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn page_count(&self) -> usize {
        self.ivars().cache.borrow().layout.pages.len().max(1)
    }

    fn recompute_if_needed(&self, page_w: f64, page_h: f64) {
        let ivars = self.ivars();
        let changed = {
            let c = ivars.cache.borrow();
            (c.page_w - page_w).abs() > 0.5 || (c.page_h - page_h).abs() > 0.5
        };
        if changed {
            let base_cell = ivars.cache.borrow().base_cell;
            let layout = compute_print_layout(ivars.rows.len(), ivars.cols, base_cell, (page_w as f32, page_h as f32));
            let pages = layout.pages.len().max(1);
            *ivars.cache.borrow_mut() = CachedLayout { page_w, page_h, layout, base_cell };
            self.setFrameSize(NSSize::new(page_w, page_h * pages as f64));
        }
    }
}

struct AccessoryIvars {
    bw: Rc<Cell<bool>>,
    view: Retained<PrintView>,
}

define_class!(
    #[unsafe(super(NSViewController))]
    #[thread_kind = MainThreadOnly]
    #[ivars = AccessoryIvars]
    struct AccessoryController;

    impl AccessoryController {
        #[unsafe(method(loadView))]
        fn load_view(&self) {
            let Some(mtm) = MainThreadMarker::new() else { return };
            let container = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(260.0, 44.0)));
            let title = NSString::from_str(BLACK_AND_WHITE_LABEL);
            let target: &AnyObject = self.as_ref();
            let checkbox = unsafe { NSButton::checkboxWithTitle_target_action(&title, Some(target), Some(sel!(toggled:)), mtm) };
            checkbox.setState(if self.ivars().bw.get() { NSControlStateValueOn } else { NSControlStateValueOff });
            checkbox.setFrame(NSRect::new(NSPoint::new(16.0, 10.0), NSSize::new(220.0, 24.0)));
            container.addSubview(&checkbox);
            self.setView(&container);
        }

        #[unsafe(method(toggled:))]
        fn toggled(&self, sender: &NSButton) {
            let key = NSString::from_str("blackAndWhite");
            self.willChangeValueForKey(&key);
            self.ivars().bw.set(sender.state() == NSControlStateValueOn);
            self.didChangeValueForKey(&key);
            self.ivars().view.setNeedsDisplay(true);
        }

        #[unsafe(method(blackAndWhite))]
        fn black_and_white(&self) -> bool {
            self.ivars().bw.get()
        }
    }

    unsafe impl NSObjectProtocol for AccessoryController {}

    unsafe impl NSPrintPanelAccessorizing for AccessoryController {
        #[unsafe(method_id(localizedSummaryItems))]
        fn localized_summary_items(&self) -> Retained<NSArray<NSDictionary<NSPrintPanelAccessorySummaryKey, NSString>>> {
            let name = NSString::from_str(BLACK_AND_WHITE_LABEL);
            let desc = NSString::from_str(if self.ivars().bw.get() { "Yes" } else { "No" });
            let keys: [&NSPrintPanelAccessorySummaryKey; 2] = unsafe { [NSPrintPanelAccessorySummaryItemNameKey, NSPrintPanelAccessorySummaryItemDescriptionKey] };
            let dict = NSDictionary::from_slices(&keys, &[&*name, &*desc]);
            NSArray::from_retained_slice(&[dict])
        }

        #[unsafe(method_id(keyPathsForValuesAffectingPreview))]
        fn key_paths_for_values_affecting_preview(&self) -> Retained<NSSet<NSString>> {
            let key = NSString::from_str("blackAndWhite");
            NSSet::setWithObject(&*key)
        }
    }
);

impl AccessoryController {
    fn new(mtm: MainThreadMarker, bw: Rc<Cell<bool>>, view: Retained<PrintView>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(AccessoryIvars { bw, view });
        let controller: Retained<Self> = unsafe { msg_send![super(this), initWithNibName: None::<&NSString>, bundle: None::<&NSBundle>] };
        controller.setTitle(Some(&NSString::from_str(PAGE_TITLE)));
        controller
    }
}

/// Shell > Page Setup...
pub fn page_setup(_owner: isize, setup: &mut Setup) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let info = make_print_info(setup);
    let panel = NSPageLayout::pageLayout(mtm);
    if panel.runModalWithPrintInfo(&info) == NSModalResponseOK {
        setup.sync_from_ns(&info);
    }
}

/// Runs the macOS print panel and prints the laid out terminal rows.
#[allow(clippy::too_many_arguments)]
pub fn print(_owner: isize, setup: &mut Setup, title: &str, rows: &mut [Row], black_and_white: &mut bool, cols: usize, family: &str, size_pt: f32) -> Result<bool, String> {
    let Some(mtm) = MainThreadMarker::new() else {
        return Err("Printing can only run on the main thread.".to_string());
    };
    let info = make_print_info(setup);
    let page = printable_size_of(&info);
    let bw = Rc::new(Cell::new(*black_and_white));
    let view = PrintView::new(mtm, rows.to_vec(), cols, family.to_string(), size_pt, bw.clone(), page);
    let op = NSPrintOperation::printOperationWithView_printInfo(&view, &info);
    op.setJobTitle(Some(&NSString::from_str(title)));
    op.setShowsPrintPanel(true);
    op.setShowsProgressPanel(true);
    let panel = op.printPanel();
    panel.setOptions(
        NSPrintPanelOptions::ShowsCopies
            | NSPrintPanelOptions::ShowsPageRange
            | NSPrintPanelOptions::ShowsPaperSize
            | NSPrintPanelOptions::ShowsOrientation
            | NSPrintPanelOptions::ShowsScaling
            | NSPrintPanelOptions::ShowsPreview,
    );
    let accessory = AccessoryController::new(mtm, bw.clone(), view);
    unsafe {
        panel.addAccessoryController(&accessory);
    }
    let printed = op.runOperation();
    if printed {
        setup.sync_from_ns(&op.printInfo());
        *black_and_white = bw.get();
        if *black_and_white {
            crate::print::black_and_white(rows);
        }
    }
    Ok(printed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_defaults_and_margins() {
        let s = Setup::default();
        assert_eq!(s.width_pt, 612.0);
        assert_eq!(s.height_pt, 792.0);
        assert_eq!(s.left, 36.0);
        assert_eq!(s.right, 36.0);
        assert_eq!(s.top, 36.0);
        assert_eq!(s.bottom, 36.0);
        assert!(!s.landscape);
        assert_eq!(s.printable_size(), (540.0, 720.0));
    }

    #[test]
    fn setup_landscape_swaps_printable_rect() {
        let mut s = Setup::default();
        s.landscape = true;
        assert_eq!(s.effective_paper_size(), (792.0, 612.0));
        assert_eq!(s.printable_size(), (720.0, 540.0));

        // Even if width/height were stored landscape, toggling portrait restores portrait bounds.
        s.width_pt = 792.0;
        s.height_pt = 612.0;
        s.landscape = false;
        assert_eq!(s.effective_paper_size(), (612.0, 792.0));
        assert_eq!(s.printable_size(), (540.0, 720.0));
    }

    #[test]
    fn layout_scales_wide_rows_and_paginates() {
        let l = compute_print_layout(100, 200, (7.2, 14.4), (540.0, 720.0));
        assert!(l.scale < 1.0, "200 cols * 7.2pt = 1440pt must scale down for 540pt page");
        assert!((l.scale - (540.0 / 1440.0)).abs() < 1e-5);
        assert!(!l.pages.is_empty());
        assert_eq!(l.pages.last().unwrap().end, 100);
    }

    #[test]
    fn print_off_main_thread_returns_error() {
        let handle = std::thread::spawn(|| {
            let mut setup = Setup::default();
            let mut bw = false;
            print(0, &mut setup, "t", &mut [], &mut bw, 80, "Menlo", 12.0)
        });
        let err = handle.join().unwrap().unwrap_err();
        assert!(err.contains("main thread"), "{err}");
    }
}
