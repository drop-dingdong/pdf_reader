//! 小端页表，保留 f32 原始精度。只支持当前后端产生的内部跳转，不从缓存恢复 URI。
use super::*;
use sha2::{Digest, Sha256};

// 页表格式、原点/目的地语义、PDFium 解析约定变化时递增。
const FORMAT: &[u8] = b"PDF-READER-NAV-1";
const DEPTH: usize = 48;
const MAX_NODES: usize = 200_000;
const LIMIT: f32 = 10_000_000.0;

pub(in crate::app::document) struct Table {
    pub pages: Vec<PageGeometry>,
    pub nav: NavigationIndex,
}

fn number(bytes: &mut Vec<u8>, n: usize) -> Option<()> {
    bytes.extend_from_slice(&u32::try_from(n).ok()?.to_le_bytes());
    Some(())
}

fn floats(bytes: &mut Vec<u8>, values: &[f32]) -> Option<()> {
    for value in values {
        if !value.is_finite() || value.abs() > LIMIT {
            return None;
        }
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    Some(())
}

fn destination(bytes: &mut Vec<u8>, dest: Option<&Destination>, count: usize) -> Option<()> {
    match dest {
        None => bytes.push(0),
        Some(Destination::Page { page, offset }) if (page.get() as usize) < count => {
            bytes.push(if offset.is_some() { 2 } else { 1 });
            bytes.extend_from_slice(&page.get().to_le_bytes());
            if let Some(p) = offset {
                floats(bytes, &[p.x, p.y])?;
            }
        }
        _ => return None,
    }
    Some(())
}

fn outline(
    bytes: &mut Vec<u8>,
    nodes: &[OutlineNode],
    count: usize,
    depth: usize,
    remaining: &mut usize,
) -> Option<()> {
    if depth > DEPTH {
        return None;
    }
    *remaining = remaining.checked_sub(nodes.len())?;
    number(bytes, nodes.len())?;
    for node in nodes {
        if bytes.len().checked_add(node.title.len())? > MAX_FILE {
            return None;
        }
        number(bytes, node.title.len())?;
        bytes.extend_from_slice(node.title.as_bytes());
        destination(bytes, node.destination.as_ref(), count)?;
        outline(bytes, &node.children, count, depth + 1, remaining)?;
    }
    Some(())
}

pub(super) fn encode(
    header: &[u8],
    pages: &[PageGeometry],
    nav: &NavigationIndex,
) -> Option<Vec<u8>> {
    if pages.is_empty()
        || pages.len() != nav.links_by_page.len()
        || !nav.named_destinations.is_empty()
        || !nav.unresolved.is_empty()
    {
        return None;
    }
    let mut bytes = FORMAT.to_vec();
    bytes.extend_from_slice(header);
    number(&mut bytes, pages.len())?;
    let mut remaining = MAX_NODES;
    for (p, links) in pages.iter().zip(&nav.links_by_page) {
        if p.size.width <= 0. || p.size.height <= 0. || bytes.len() > MAX_FILE {
            return None;
        }
        floats(
            &mut bytes,
            &[p.size.width, p.size.height, p.origin.x, p.origin.y],
        )?;
        bytes.push((p.rotation.degrees() / 90) as u8);
        remaining = remaining.checked_sub(links.len())?;
        number(&mut bytes, links.len())?;
        for link in links {
            let r = link.rect;
            floats(&mut bytes, &[r.x, r.y, r.width, r.height])?;
            destination(&mut bytes, Some(&link.destination), pages.len())?;
        }
    }
    outline(&mut bytes, &nav.outline, pages.len(), 0, &mut remaining)?;
    if bytes.len() + 32 > MAX_FILE {
        return None;
    }
    bytes.extend_from_slice(&Sha256::digest(&bytes));
    Some(bytes)
}

struct Reader<'a> {
    bytes: &'a [u8],
    pages: u32,
    remaining: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (data, rest) = self.bytes.split_at_checked(n)?;
        self.bytes = rest;
        Some(data)
    }
    fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn num(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn len(&mut self) -> Option<usize> {
        let n = self.num()? as usize;
        self.remaining = self.remaining.checked_sub(n)?;
        Some(n)
    }
    fn float(&mut self) -> Option<f32> {
        let v = f32::from_bits(self.num()?);
        (v.abs() <= LIMIT).then_some(v)
    }
    fn point(&mut self) -> Option<Point> {
        Some(Point::new(self.float()?, self.float()?))
    }
    fn dest(&mut self) -> Option<Option<Destination>> {
        let tag = self.byte()?;
        if tag == 0 {
            return Some(None);
        }
        let page = self.num()?;
        if page >= self.pages {
            return None;
        }
        let offset = match tag {
            1 => None,
            2 => Some(self.point()?),
            _ => return None,
        };
        Some(Some(Destination::Page {
            page: PageIndex::new(page),
            offset,
        }))
    }
    fn outline(&mut self, depth: usize) -> Option<Vec<OutlineNode>> {
        if depth > DEPTH {
            return None;
        }
        let mut nodes = Vec::new();
        for _ in 0..self.len()? {
            let size = self.num()? as usize;
            let title = std::str::from_utf8(self.take(size)?).ok()?.to_owned();
            nodes.push(OutlineNode {
                title,
                destination: self.dest()?,
                children: self.outline(depth + 1)?,
            });
        }
        Some(nodes)
    }
}

pub(super) fn decode(bytes: &[u8], header: &[u8], count: u32) -> Option<Table> {
    let (data, check) = bytes.split_at_checked(bytes.len().checked_sub(32)?)?;
    let payload = data.strip_prefix(FORMAT)?.strip_prefix(header)?;
    if count == 0 || bytes.len() > MAX_FILE || Sha256::digest(data).as_slice() != check {
        return None;
    }
    let mut r = Reader {
        bytes: payload,
        pages: count,
        remaining: MAX_NODES,
    };
    if r.num()? != count {
        return None;
    }
    let mut pages = Vec::new();
    let mut nav = NavigationIndex::default();
    for _ in 0..count {
        let size = Size::new(r.float()?, r.float()?);
        if size.width <= 0. || size.height <= 0. {
            return None;
        }
        let origin = r.point()?;
        let quarter = r.byte()?;
        if quarter > 3 {
            return None;
        }
        pages.push(PageGeometry::with_origin(
            size,
            Rotation::from_degrees(i32::from(quarter) * 90)?,
            origin,
        ));
        let mut links = Vec::new();
        for _ in 0..r.len()? {
            let rect = Rect::new(r.float()?, r.float()?, r.float()?, r.float()?);
            links.push(Link {
                rect,
                destination: r.dest()??,
            });
        }
        nav.links_by_page.push(links);
    }
    nav.outline = r.outline(0)?;
    r.bytes.is_empty().then_some(Table { pages, nav })
}
