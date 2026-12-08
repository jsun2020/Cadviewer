use std::collections::HashMap;
use std::sync::OnceLock;

use crate::plot::extent::ExtentIndex;
use crate::dxf::entities::{BlockRecord, RawEntity, read_blocks, read_section};
use crate::dxf::lexer::lex;
use crate::dxf::tables::{
    HeaderVars, LayerRecord, LtypeRecord, StyleRecord, read_header, read_layers, read_ltypes,
    read_styles,
};

#[derive(Debug)]
pub struct Document {
    pub header: HeaderVars,
    pub layers: HashMap<String, LayerRecord>,
    pub ltypes: HashMap<String, LtypeRecord>,
    /// TEXTSTYLE records, keyed upper-case.
    pub styles: HashMap<String, StyleRecord>,
    pub blocks: HashMap<String, BlockRecord>,
    /// Model-space and paper-space entities from the ENTITIES section only.
    /// Block bodies live in `blocks` and are reached through INSERT.
    pub entities: Vec<RawEntity>,
    /// Bounding boxes of blocks and root entities, built on first use and
    /// shared by every page that is plotted from this document.
    extents: OnceLock<ExtentIndex>,
}

impl Document {
    /// The document's extent index, built once on first call.
    pub fn extents(&self) -> &ExtentIndex {
        self.extents.get_or_init(|| ExtentIndex::build(self))
    }

    pub fn parse(bytes: &[u8]) -> Result<Document, String> {
        let pairs = lex(bytes)?;
        let header = read_header(&pairs);
        let cp = header.codepage;
        Ok(Document {
            layers: read_layers(&pairs, cp),
            ltypes: read_ltypes(&pairs, cp),
            styles: read_styles(&pairs, cp),
            blocks: read_blocks(&pairs, cp),
            entities: read_section(&pairs, "ENTITIES"),
            header,
            extents: OnceLock::new(),
        })
    }

    pub fn layer(&self, name: &str) -> Option<&LayerRecord> {
        self.layers.get(name)
    }

    /// Look a style up by the name an entity's group 7 carries.
    ///
    /// An absent or unknown name falls back to `Standard`, which is what
    /// AutoCAD does and what all 504 ATTRIBs in the reference drawing —
    /// none of which carry a group 7 — depend on.
    pub fn style(&self, name: &str) -> Option<&StyleRecord> {
        let key = name.trim();
        if !key.is_empty()
            && let Some(found) = self.styles.get(&key.to_ascii_uppercase())
        {
            return Some(found);
        }
        self.styles.get("STANDARD")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::Codepage;

    const SRC: &[u8] = b"  0\nSECTION\n  2\nHEADER\n  9\n$DWGCODEPAGE\n  3\nANSI_936\n  0\nENDSEC\n  0\nSECTION\n  2\nTABLES\n  0\nTABLE\n  2\nLAYER\n  0\nLAYER\n  2\nWALL\n 62\n4\n370\n35\n  6\nCONTINUOUS\n  0\nENDTAB\n  0\nENDSEC\n  0\nSECTION\n  2\nBLOCKS\n  0\nBLOCK\n  2\nFRAME\n  0\nLINE\n  8\nWALL\n 10\n0.0\n 20\n0.0\n 11\n10.0\n 21\n0.0\n  0\nENDBLK\n  0\nENDSEC\n  0\nSECTION\n  2\nENTITIES\n  0\nLINE\n  8\nWALL\n 10\n1.0\n 20\n2.0\n 11\n3.0\n 21\n4.0\n370\n15\n  0\nINSERT\n  8\n0\n  2\nFRAME\n 10\n100.0\n 20\n200.0\n  0\nENDSEC\n  0\nEOF\n";

    #[test]
    fn parses_a_document_end_to_end() {
        let d = Document::parse(SRC).expect("parse should succeed");
        assert_eq!(d.header.codepage, Codepage::Gbk);
        assert_eq!(d.layers["WALL"].lineweight, 35);
        assert_eq!(d.blocks["FRAME"].entities.len(), 1);
        assert_eq!(d.entities.len(), 2);
    }

    #[test]
    fn entity_accessors_read_group_codes() {
        let d = Document::parse(SRC).unwrap();
        let line = &d.entities[0];
        assert_eq!(line.kind, "LINE");
        assert_eq!(line.layer(d.header.codepage), "WALL");
        assert_eq!(line.f64(10, 0.0), 1.0);
        assert_eq!(line.f64(21, 0.0), 4.0);
        assert_eq!(line.int(370, -1), 15);
        assert_eq!(line.int(62, 256), 256, "absent codes return the default");
    }

    #[test]
    fn insert_carries_its_block_name() {
        let d = Document::parse(SRC).unwrap();
        let insert = &d.entities[1];
        assert_eq!(insert.kind, "INSERT");
        assert_eq!(insert.text(2, d.header.codepage).as_deref(), Some("FRAME"));
    }

    #[test]
    fn block_contents_are_not_leaked_into_root_entities() {
        // The BLOCKS section also contains a LINE. It must not appear in
        // `entities`, or every block body would be drawn twice: once at the
        // origin and once through its INSERT.
        let d = Document::parse(SRC).unwrap();
        assert_eq!(d.entities.iter().filter(|e| e.kind == "LINE").count(), 1);
    }

    #[test]
    fn an_entity_without_a_style_name_falls_back_to_standard() {
        let src = b"  0\nSECTION\n  2\nTABLES\n  0\nTABLE\n  2\nSTYLE\n  0\nSTYLE\n  2\nStandard\n  3\nisocp.shx\n  4\nhztxt.shx\n 41\n0.707\n  0\nENDTAB\n  0\nENDSEC\n  0\nEOF\n";
        let d = Document::parse(src).unwrap();
        assert_eq!(d.style("").unwrap().primary, "isocp.shx");
        assert_eq!(d.style("NoSuchStyle").unwrap().primary, "isocp.shx");
        assert_eq!(d.style("standard").unwrap().primary, "isocp.shx");
    }
}
