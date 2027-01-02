//! 单独进程串行比较两条路径，避免裸 FFI 与其他 PDFium 测试并发。
use std::sync::Arc;

use backend_pdfium::{fixtures, readback, PdfiumBackend};
use pdfcore::prelude::*;

#[test]
fn combined_scan_preserves_geometry_navigation_and_raw_annotations() {
    if let Err(error) = backend_pdfium::pdfium() {
        assert_ne!(
            std::env::var("PDF_READER_REQUIRE_PDFIUM").as_deref(),
            Ok("1"),
            "{error}"
        );
        return;
    }
    let backend = PdfiumBackend::new();
    let control = readback::ScanControl::default();
    let bytes: Arc<[u8]> = fixtures::linked_pages_pdf(8).into();
    let loaded = backend.load_shared(bytes.clone(), None).unwrap();
    control.cancel();
    assert!(matches!(
        loaded.scan_with_control(&control),
        Err(CoreError::Cancelled)
    ));
    assert_eq!(control.progress(), None);
    let next = readback::ScanControl::default();
    let scan = backend
        .load_shared(bytes, None)
        .unwrap()
        .scan_with_control(&next)
        .unwrap();
    assert_eq!(next.progress(), Some((8, 8)));
    assert!(scan.combined);
    for bytes in [
        fixtures::two_page_pdf(),
        fixtures::linked_pages_pdf(32),
        fixtures::nested_outline_pdf(),
        fixtures::offset_media_box_pdf(),
        fixtures::annotation_index_pdf(),
        fixtures::annotation_identity_pdf(),
        fixtures::linked_annotations_pdf(),
    ] {
        let bytes: Arc<[u8]> = bytes.into();
        let expected = backend.open_shared(bytes.clone(), None).unwrap().document;
        let annotations = readback::read_bytes(&bytes, None).unwrap();
        let scan = backend
            .load_shared(bytes, None)
            .unwrap()
            .scan_with_annotations()
            .unwrap();
        assert!(scan.combined);
        let actual = scan.opened.document;
        assert_eq!(actual.info(), expected.info());
        assert_eq!(
            actual.page_geometries().unwrap(),
            expected.page_geometries().unwrap()
        );
        assert_eq!(actual.navigation().unwrap(), expected.navigation().unwrap());
        assert_eq!(scan.readback.unwrap(), annotations);
    }

    let scan = backend
        .load_shared(fixtures::mixed_links_pdf().into(), None)
        .unwrap()
        .scan_with_annotations()
        .unwrap();
    assert!(scan.combined);
    let annotations = scan.readback.unwrap();
    assert_eq!(annotations.page_counts, [Some(4), Some(0)]);
    assert_eq!(annotations.annotations.len(), 1);
    let nav = scan.opened.document.navigation().unwrap();
    let page = PageIndex::new(1);
    assert_eq!(
        nav.links_by_page[0],
        [
            Link {
                rect: Rect::new(30., 40., 100., 20.),
                destination: Destination::Page {
                    page,
                    offset: Some(Point::new(12., 345.))
                }
            },
            Link {
                rect: Rect::new(30., 100., 100., 20.),
                destination: Destination::Page { page, offset: None }
            },
        ]
    );
    assert!(nav.links_by_page[1].is_empty());
}
