//! Spreadsheets (XLSX, XLS, ODS) to Markdown tables, via calamine.

use std::collections::BTreeMap;
use std::fmt::Display;
use std::io::{Cursor, Read, Seek};

use calamine::{Data, ExcelDateTime, Ods, Reader, Xls, Xlsx, open_workbook_from_rs};

use super::text::{gfm_table, truncate_utf8};
use super::zipio::ZipDoc;
use super::{DocKind, ParsedDocument};

/// Maximum number of non-empty rows rendered per sheet.
const MAX_SHEET_ROWS: usize = 10_000;
/// Maximum number of columns rendered per sheet.
const MAX_SHEET_COLS: usize = 512;
/// Maximum bytes kept per cell (Excel's own limit is 32,767 characters).
const MAX_CELL_BYTES: usize = 32 * 1024;
/// Maximum total cell text kept per workbook.
const MAX_WORKBOOK_BYTES: usize = 64 * 1024 * 1024;
/// Maximum number of non-empty cells kept per workbook.
const MAX_WORKBOOK_CELLS: usize = 2_000_000;
/// Maximum number of table cells (rows x columns) rendered per sheet.
const MAX_RENDERED_CELLS: usize = 1_000_000;

/// Remaining workbook-wide allowances.
struct Budget {
    bytes: usize,
    cells: usize,
}

impl Budget {
    fn exhausted(&self) -> bool {
        self.bytes == 0 || self.cells == 0
    }
}

/// Converts a workbook to Markdown: one `## <sheet>` section per non-empty
/// sheet, each holding a GFM table of the used range.
pub(crate) fn parse(kind: DocKind, bytes: &[u8]) -> Result<ParsedDocument, String> {
    let mut budget = Budget {
        bytes: MAX_WORKBOOK_BYTES,
        cells: MAX_WORKBOOK_CELLS,
    };
    let mut warnings = Vec::new();
    let sheets = match kind {
        DocKind::Xlsx => {
            ZipDoc::open(bytes)?.check_limits()?;
            let mut workbook: Xlsx<_> = open_workbook_from_rs(Cursor::new(bytes))
                .map_err(|e| format!("invalid XLSX workbook: {e}"))?;
            read_xlsx(&mut workbook, &mut budget, &mut warnings)
        }
        DocKind::Ods => {
            ZipDoc::open(bytes)?.check_limits()?;
            let mut workbook: Ods<_> = open_workbook_from_rs(Cursor::new(bytes))
                .map_err(|e| format!("invalid ODS spreadsheet: {e}"))?;
            read_ranges(&mut workbook, &mut budget, &mut warnings)
        }
        DocKind::Xls => {
            let mut workbook: Xls<_> = open_workbook_from_rs(Cursor::new(bytes))
                .map_err(|e| format!("invalid XLS workbook: {e}"))?;
            read_ranges(&mut workbook, &mut budget, &mut warnings)
        }
        other => return Err(format!("{other:?} is not a spreadsheet format")),
    };

    let mut markdown = String::new();
    for (name, grid) in sheets {
        let cols_truncated = grid.cols_truncated();
        let Some((rows, truncated_rows)) = grid.into_rows() else {
            continue;
        };
        if !markdown.is_empty() {
            markdown.push_str("\n\n");
        }
        markdown.push_str(&format!("## {}\n\n{}", name.trim(), gfm_table(&rows)));
        if truncated_rows {
            markdown.push_str(&format!(
                "\n\n*Note: only the first {} non-empty rows of this sheet are shown.*",
                rows.len()
            ));
        }
        if cols_truncated {
            warnings.push(format!(
                "sheet {name}: only the first {MAX_SHEET_COLS} columns are shown"
            ));
        }
    }
    if budget.exhausted() {
        warnings.push(
            "workbook exceeds the cell/text limits; remaining cells were skipped".to_string(),
        );
    }
    Ok(ParsedDocument {
        markdown,
        title: None,
        num_pages: None,
        warnings,
    })
}

/// Reads every sheet of an XLSX workbook by streaming its cells, so a sheet
/// with a huge declared extent never materialises as a dense range.
fn read_xlsx<RS: Read + Seek>(
    workbook: &mut Xlsx<RS>,
    budget: &mut Budget,
    warnings: &mut Vec<String>,
) -> Vec<(String, Grid)> {
    let mut out = Vec::new();
    for name in workbook.sheet_names() {
        let mut grid = Grid::default();
        match workbook.worksheet_cells_reader(&name) {
            Ok(mut reader) => loop {
                match reader.next_cell() {
                    Ok(Some(cell)) => {
                        let (row, col) = cell.get_position();
                        let value = Data::from(cell.get_value().clone());
                        if !grid.add(row, col, format_cell(&value), budget) {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        warnings.push(format!("sheet {name}: {e}"));
                        break;
                    }
                }
            },
            Err(e) => warnings.push(format!("sheet {name} could not be read: {e}")),
        }
        out.push((name, grid));
    }
    out
}

/// Reads every sheet through calamine's dense range API (XLS, ODS).
fn read_ranges<RS, R>(
    workbook: &mut R,
    budget: &mut Budget,
    warnings: &mut Vec<String>,
) -> Vec<(String, Grid)>
where
    RS: Read + Seek,
    R: Reader<RS>,
    R::Error: Display,
{
    let mut out = Vec::new();
    for name in workbook.sheet_names() {
        let mut grid = Grid::default();
        match workbook.worksheet_range(&name) {
            Ok(range) => {
                let (start_row, start_col) = range.start().unwrap_or((0, 0));
                for (r, c, value) in range.used_cells() {
                    let row = start_row.saturating_add(u32::try_from(r).unwrap_or(u32::MAX));
                    let col = start_col.saturating_add(u32::try_from(c).unwrap_or(u32::MAX));
                    if !grid.add(row, col, format_cell(value), budget) {
                        break;
                    }
                }
            }
            Err(e) => warnings.push(format!("sheet {name} could not be read: {e}")),
        }
        out.push((name, grid));
    }
    out
}

/// The non-empty cells of one sheet, bounded in rows, columns and bytes.
#[derive(Default)]
struct Grid {
    cells: BTreeMap<u32, BTreeMap<u32, String>>,
    truncated_rows: bool,
}

impl Grid {
    /// Adds a cell. Returns `false` once the workbook budget is spent.
    fn add(&mut self, row: u32, col: u32, mut text: String, budget: &mut Budget) -> bool {
        if text.trim().is_empty() {
            return true;
        }
        truncate_utf8(&mut text, MAX_CELL_BYTES);
        if !self.cells.contains_key(&row) && self.cells.len() >= MAX_SHEET_ROWS {
            self.truncated_rows = true;
            // Keep the lowest-numbered rows even if cells arrive out of order.
            match self.cells.last_key_value() {
                Some((&last, _)) if row < last => {
                    self.cells.remove(&last);
                }
                _ => return true,
            }
        }
        if text.len() > budget.bytes || budget.cells == 0 {
            budget.bytes = 0;
            return false;
        }
        budget.bytes -= text.len();
        budget.cells -= 1;
        self.cells.entry(row).or_default().insert(col, text);
        true
    }

    /// Column bounds (min, max) of the non-empty cells.
    fn col_bounds(&self) -> Option<(u32, u32)> {
        let min_col = self
            .cells
            .values()
            .filter_map(|r| r.keys().next())
            .min()
            .copied()?;
        let max_col = self
            .cells
            .values()
            .filter_map(|r| r.keys().next_back())
            .max()
            .copied()?;
        Some((min_col, max_col))
    }

    /// Number of columns spanned by the non-empty cells.
    fn span(&self) -> usize {
        self.col_bounds().map_or(0, |(min, max)| {
            usize::try_from(max - min)
                .unwrap_or(usize::MAX)
                .saturating_add(1)
        })
    }

    /// True when columns beyond [`MAX_SHEET_COLS`] are dropped.
    fn cols_truncated(&self) -> bool {
        self.span() > MAX_SHEET_COLS
    }

    /// Dense rows of the used range (first row = header) and whether rows
    /// were dropped, or `None` when the sheet is empty. Leading/trailing
    /// empty columns are dropped; rows x columns is capped at
    /// [`MAX_RENDERED_CELLS`].
    fn into_rows(self) -> Option<(Vec<Vec<String>>, bool)> {
        let (min_col, _) = self.col_bounds()?;
        let width = self.span().clamp(1, MAX_SHEET_COLS);
        let max_rows = (MAX_RENDERED_CELLS / width).max(1);
        let truncated = self.truncated_rows || self.cells.len() > max_rows;
        let rows = self
            .cells
            .into_values()
            .take(max_rows)
            .map(|cells| {
                let mut row = vec![String::new(); width];
                for (col, text) in cells {
                    let idx = usize::try_from(col - min_col).unwrap_or(usize::MAX);
                    if let Some(slot) = row.get_mut(idx) {
                        *slot = text;
                    }
                }
                row
            })
            .collect();
        Some((rows, truncated))
    }
}

/// Formats a cell value for Markdown.
fn format_cell(value: &Data) -> String {
    match value {
        Data::Int(i) => i.to_string(),
        Data::Float(f) => format_float(*f),
        Data::String(s) => s.clone(),
        Data::Bool(b) => b.to_string(),
        Data::DateTime(dt) => format_datetime(dt),
        Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Error(_) => "#ERR".to_string(),
        Data::Empty => String::new(),
    }
}

/// Formats a float without a spurious `.0` for whole numbers.
fn format_float(f: f64) -> String {
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e15 {
        format!("{}", f as i64)
    } else {
        format!("{f}")
    }
}

/// Formats an Excel date/time (ISO-like) or duration (`h:mm:ss`).
fn format_datetime(dt: &ExcelDateTime) -> String {
    let value = dt.as_f64();
    if !value.is_finite() {
        return format_float(value);
    }
    if dt.is_duration() {
        let total = (value * 86_400.0).round();
        if total.abs() > 1e12 {
            return format_float(value);
        }
        let sign = if total < 0.0 { "-" } else { "" };
        let secs = total.abs() as u64;
        return format!(
            "{sign}{}:{:02}:{:02}",
            secs / 3600,
            (secs / 60) % 60,
            secs % 60
        );
    }
    let (y, mo, d, h, mi, s, _) = dt.to_ymd_hms_milli();
    if (0.0..1.0).contains(&value) {
        format!("{h:02}:{mi:02}:{s:02}")
    } else if h == 0 && mi == 0 && s == 0 {
        format!("{y:04}-{mo:02}-{d:02}")
    } else {
        format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
    }
}
