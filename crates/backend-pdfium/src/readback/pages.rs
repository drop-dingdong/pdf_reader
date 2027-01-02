//! 借用注释读回的页句柄。所有句柄只在当前页有效，向外只交付值类型。
use std::ffi::{c_int, c_ulong, c_void};

use libloading::{Library, Symbol};
use pdfcore::prelude::*;

use crate::document::page_geometry_from_display;
use crate::writeback::FsRectF;

#[derive(Default)]
pub(crate) struct PageData {
    pub geometries: Vec<PageGeometry>,
    pub links_by_page: Vec<Vec<Link>>,
}

type Handle = *mut c_void;
type Dimension = unsafe extern "C" fn(Handle) -> f32;
type Bounds = unsafe extern "C" fn(Handle, *mut FsRectF) -> c_int;
type Location = unsafe extern "C" fn(
    Handle,
    *mut c_int,
    *mut c_int,
    *mut c_int,
    *mut f32,
    *mut f32,
    *mut f32,
) -> c_int;

/// 这些符号只用于合并扫描，缺失时仍可独立读回注释和扫描页面。
pub(super) struct Collector<'a> {
    out: &'a mut PageData,
    width: Symbol<'a, Dimension>,
    height: Symbol<'a, Dimension>,
    rotation: Symbol<'a, unsafe extern "C" fn(Handle) -> c_int>,
    bounds: Symbol<'a, Bounds>,
    enumerate: Symbol<'a, unsafe extern "C" fn(Handle, *mut c_int, *mut Handle) -> c_int>,
    rect: Symbol<'a, Bounds>,
    dest: Symbol<'a, unsafe extern "C" fn(Handle, Handle) -> Handle>,
    index: Symbol<'a, unsafe extern "C" fn(Handle, Handle) -> c_int>,
    view: Symbol<'a, unsafe extern "C" fn(Handle, *mut c_ulong, *mut f32) -> c_ulong>,
    location: Symbol<'a, Location>,
}

impl<'a> Collector<'a> {
    pub(super) fn new(lib: &'a Library, out: &'a mut PageData) -> Option<Self> {
        // 与 Ffi 共享同一个动态库，签名见 fpdfview.h / fpdf_edit.h / fpdf_doc.h。
        unsafe {
            Some(Self {
                out,
                width: lib.get(b"FPDF_GetPageWidthF\0").ok()?,
                height: lib.get(b"FPDF_GetPageHeightF\0").ok()?,
                rotation: lib.get(b"FPDFPage_GetRotation\0").ok()?,
                bounds: lib.get(b"FPDF_GetPageBoundingBox\0").ok()?,
                enumerate: lib.get(b"FPDFLink_Enumerate\0").ok()?,
                rect: lib.get(b"FPDFLink_GetAnnotRect\0").ok()?,
                dest: lib.get(b"FPDFLink_GetDest\0").ok()?,
                index: lib.get(b"FPDFDest_GetDestPageIndex\0").ok()?,
                view: lib.get(b"FPDFDest_GetView\0").ok()?,
                location: lib.get(b"FPDFDest_GetLocationInPage\0").ok()?,
            })
        }
    }

    /// 调用方保证 page 属于 document，二者仍有效，并独占 PDFium。
    pub(super) unsafe fn collect(&mut self, document: Handle, page: Handle) {
        let rotation = match (self.rotation)(page) {
            0 => Rotation::None,
            1 => Rotation::Clockwise90,
            2 => Rotation::Clockwise180,
            3 => Rotation::Clockwise270,
            _ => return, // 页表不完整，调用方会丢弃整张表。
        };
        let mut bounds = FsRectF::default();
        let origin = if (self.bounds)(page, &mut bounds) != 0 {
            Point::new(bounds.left, bounds.bottom)
        } else {
            Point::ORIGIN
        };
        let displayed = Size::new((self.width)(page), (self.height)(page));
        let geometry = page_geometry_from_display(displayed, rotation, origin);
        let mut links = Vec::new();
        // 游标是 /Annots 的下一个位置，混合便签和链接时不能按已读链接数推进。
        let mut cursor = 0;
        loop {
            let previous = cursor;
            let mut link = std::ptr::null_mut();
            if (self.enumerate)(page, &mut cursor, &mut link) == 0 {
                break;
            }
            if cursor <= previous || link.is_null() {
                return;
            }
            let dest = (self.dest)(document, link);
            if dest.is_null() {
                continue;
            }
            let index = (self.index)(document, dest);
            let mut r = FsRectF::default();
            if index < 0 || (self.rect)(link, &mut r) == 0 {
                continue;
            }
            links.push(Link {
                rect: Rect::new(
                    r.left - origin.x,
                    r.bottom - origin.y,
                    r.right - r.left,
                    r.top - r.bottom,
                ),
                destination: Destination::Page {
                    page: PageIndex::new(index as u32),
                    offset: self.offset(dest),
                },
            });
        }
        self.out.geometries.push(geometry);
        self.out.links_by_page.push(links);
    }

    unsafe fn offset(&self, dest: Handle) -> Option<Point> {
        // 与 document::to_destination 相同，仅完整的 XYZ 坐标形成页内偏移。
        const XYZ: c_ulong = 1;
        let mut count = 0;
        let mut params = [0.; 4];
        if (self.view)(dest, &mut count, params.as_mut_ptr()) != XYZ || count != 3 {
            return None;
        }
        let (mut has_x, mut has_y, mut has_zoom) = (0, 0, 0);
        let (mut x, mut y, mut zoom) = (0., 0., 0.);
        let ok = (self.location)(
            dest,
            &mut has_x,
            &mut has_y,
            &mut has_zoom,
            &mut x,
            &mut y,
            &mut zoom,
        );
        (ok != 0 && has_x != 0 && has_y != 0).then_some(Point::new(x, y))
    }
}
