#!/usr/bin/env python3
"""Build the editable user guide from docs/user-guide.md with python-docx.

Run from any directory with a Python environment containing python-docx:
    python scripts/build_user_guide.py

The source follows Tech Doc Writer's task-oriented guide workflow:
https://github.com/kevinslin/llm/blob/main/skills/write-tech-docs/SKILL.md

This deliberately supports only the Markdown used in this guide. Render the
result and inspect every page after changing content or typography. The render
environment needs Source Han Sans SC, or another CJK font set in CJK_FONT.
"""

from pathlib import Path
import re

from docx import Document
from docx.enum.table import WD_CELL_VERTICAL_ALIGNMENT
from docx.enum.text import WD_ALIGN_PARAGRAPH
from docx.oxml import OxmlElement
from docx.oxml.ns import qn
from docx.opc.constants import RELATIONSHIP_TYPE as RT
from docx.shared import Inches, Pt, RGBColor


ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "docs/user-guide.md"
OUTPUT = ROOT / "docs/FileMaster使用说明.docx"
CJK_FONT = "Source Han Sans SC"
INLINE = re.compile(r"(\*\*.+?\*\*|`[^`]+`|\[[^\]]+\]\([^)]+\))")


def element(tag, **attributes):
    result = OxmlElement(f"w:{tag}")
    for key, value in attributes.items():
        result.set(qn(f"w:{key}"), str(value))
    return result


def set_font(target, size=None, bold=None):
    target.font.name = "Arial"
    target.font.color.rgb = RGBColor(0, 0, 0)
    if size is not None:
        target.font.size = Pt(size)
    if bold is not None:
        target.font.bold = bold
    props = target.element.get_or_add_rPr()
    fonts = props.find(qn("w:rFonts"))
    if fonts is None:
        fonts = element("rFonts")
        props.insert(0, fonts)
    for name in ("asciiTheme", "hAnsiTheme", "eastAsiaTheme", "cstheme"):
        fonts.attrib.pop(qn(f"w:{name}"), None)
    fonts.set(qn("w:eastAsia"), CJK_FONT)
    language = props.find(qn("w:lang"))
    if language is None:
        language = element("lang")
        props.append(language)
    language.set(qn("w:val"), "en-US")
    language.set(qn("w:eastAsia"), "zh-CN")


def add_inline(paragraph, value):
    for part in INLINE.split(value):
        if not part:
            continue
        link = re.fullmatch(r"\[([^\]]+)\]\(([^)]+)\)", part)
        if link:
            label, url = link.groups()
            hyperlink = OxmlElement("w:hyperlink")
            hyperlink.set(qn("r:id"), paragraph.part.relate_to(url, RT.HYPERLINK, is_external=True))
            run = OxmlElement("w:r")
            props = element("rPr")
            props.append(element("rFonts", ascii="Arial", hAnsi="Arial", eastAsia=CJK_FONT))
            props.append(element("color", val="2457A7"))
            props.append(element("u", val="single"))
            run.append(props)
            text = element("t")
            text.text = label
            run.append(text)
            hyperlink.append(run)
            paragraph._p.append(hyperlink)
        else:
            bold = part.startswith("**") and part.endswith("**")
            code = part.startswith("`") and part.endswith("`")
            text = part[2:-2] if bold else part[1:-1] if code else part
            run = paragraph.add_run(text)
            if bold:
                run.bold = True
            if code:
                run.font.name = "Consolas"
                run.font.size = Pt(10.5)


def create_numbering(document):
    numbering = document.part.numbering_part.element
    abstract_id = max(int(x.get(qn("w:abstractNumId"))) for x in numbering.findall(qn("w:abstractNum"))) + 1
    number_id = max(int(x.get(qn("w:numId"))) for x in numbering.findall(qn("w:num"))) + 1
    abstract = element("abstractNum", abstractNumId=abstract_id)
    abstract.append(element("multiLevelType", val="singleLevel"))
    level = element("lvl", ilvl=0)
    level.extend([element("start", val=1), element("numFmt", val="decimal"), element("lvlText", val="%1."), element("lvlJc", val="left")])
    props = element("pPr")
    tabs = element("tabs")
    tabs.append(element("tab", val="num", pos=340))
    props.extend([tabs, element("ind", left=340, hanging=340)])
    level.append(props)
    abstract.append(level)
    numbering.append(abstract)
    num = element("num", numId=number_id)
    num.append(element("abstractNumId", val=abstract_id))
    numbering.append(num)
    return number_id


def add_table(document, rows):
    count = len(rows[0])
    widths = [1.5, 5.5] if count == 2 else [1.45, 3.15, 2.4]
    assert len(widths) == count
    table = document.add_table(rows=0, cols=count)
    table.autofit = False
    for column, width in zip(table.columns, widths):
        column.width = Inches(width)
    props = table._tbl.tblPr
    borders = element("tblBorders")
    for side in ("top", "left", "bottom", "right", "insideH", "insideV"):
        borders.append(element(side, val="single", sz=4, color="D9D9D9"))
    props.append(borders)
    margins = element("tblCellMar")
    for side, value in (("top", 80), ("bottom", 80), ("left", 110), ("right", 110)):
        margins.append(element(side, w=value, type="dxa"))
    props.append(margins)
    for index, values in enumerate(rows):
        assert len(values) == count, values
        row = table.add_row()
        row._tr.get_or_add_trPr().append(element("cantSplit"))
        if index == 0:
            row._tr.get_or_add_trPr().append(element("tblHeader"))
        for col_index, (cell, value, width) in enumerate(zip(row.cells, values, widths)):
            cell.width = Inches(width)
            cell.vertical_alignment = WD_CELL_VERTICAL_ALIGNMENT.CENTER
            paragraph = cell.paragraphs[0]
            paragraph.style = "Guide Table"
            if col_index == 0:
                paragraph.alignment = WD_ALIGN_PARAGRAPH.CENTER
            add_inline(paragraph, value)
            if index == 0:
                cell._tc.get_or_add_tcPr().append(element("shd", fill="EAF1F8"))
                for run in paragraph.runs:
                    run.bold = True
    spacer = document.add_paragraph()
    spacer.paragraph_format.space_after = Pt(0)
    spacer.paragraph_format.line_spacing = Pt(5)
    spacer.add_run().font.size = Pt(5)


def setup(document):
    section = document.sections[0]
    section.page_width = Inches(8.5)
    section.page_height = Inches(11)
    section.top_margin = section.bottom_margin = Inches(0.7)
    section.left_margin = section.right_margin = Inches(0.75)
    section.header_distance = section.footer_distance = Inches(0.3)
    styles = document.styles
    for name in ("Normal", "Title", "Subtitle", "Heading 1", "Heading 2", "Heading 3", "List Bullet", "List Number", "Header", "Footer"):
        set_font(styles[name])
    normal = styles["Normal"]
    set_font(normal, 11.5)
    normal.paragraph_format.line_spacing = Pt(42)
    normal.paragraph_format.space_after = Pt(8)
    normal.paragraph_format.widow_control = True
    # Section headings previously followed an 8 pt paragraph gap; use 4x that gap.
    for name, size, before, after in (("Title", 25, 0, 12), ("Heading 1", 17, 32, 12), ("Heading 2", 12.5, 40, 6)):
        style = styles[name]
        set_font(style, size, True)
        style.paragraph_format.space_before = Pt(before)
        style.paragraph_format.space_after = Pt(after)
        style.paragraph_format.keep_with_next = True
        style.paragraph_format.keep_together = True
        style.paragraph_format.line_spacing = Pt(size * 1.3)
        ppr = style.element.get_or_add_pPr()
        border = ppr.find(qn("w:pBdr"))
        if border is not None:
            ppr.remove(border)
    set_font(styles["Subtitle"], 10)
    styles["Subtitle"].font.italic = False
    styles["Subtitle"].paragraph_format.space_after = Pt(12)
    for name in ("List Bullet", "List Number"):
        styles[name].paragraph_format.left_indent = Inches(0.2)
        styles[name].paragraph_format.first_line_indent = Inches(-0.2)
        styles[name].paragraph_format.space_after = Pt(8)
    table_style = styles.add_style("Guide Table", 1)
    table_style.base_style = normal
    set_font(table_style, 11)
    table_style.paragraph_format.space_after = Pt(0)
    table_style.paragraph_format.line_spacing = Pt(40)
    header = section.header.paragraphs[0]
    header.alignment = WD_ALIGN_PARAGRAPH.RIGHT
    set_font(header.add_run("FileMaster 0.2.2 使用说明"), 9)
    footer = section.footer.paragraphs[0]
    footer.alignment = WD_ALIGN_PARAGRAPH.CENTER
    set_font(footer.add_run("第 "), 9)
    field = element("fldSimple", instr="PAGE")
    footer._p.append(field)
    set_font(footer.add_run(" 页"), 9)
    document.core_properties.title = "FileMaster 使用说明"
    document.core_properties.subject = "FileMaster 0.2.2 安装与日常使用指南"
    document.core_properties.author = "FileMaster"
    document.core_properties.keywords = "FileMaster, 使用说明, 文件传输, 0.2.2"


def main():
    document = Document()
    setup(document)
    number_id = create_numbering(document)
    lines = SOURCE.read_text(encoding="utf-8").splitlines()
    index = 0
    next_page = False
    while index < len(lines):
        line = lines[index].strip()
        index += 1
        if not line:
            continue
        if line == "<!-- pagebreak -->":
            next_page = True
            continue
        if line.startswith("<!--"):
            assert line.endswith("-->"), "Only single-line comments are supported"
            continue
        if line.startswith("|"):
            rows = [[cell.strip() for cell in line.strip("|").split("|")]]
            while index < len(lines) and lines[index].startswith("|"):
                cells = [cell.strip() for cell in lines[index].strip("|").split("|")]
                index += 1
                if not all(re.fullmatch(r":?-+:?", cell) for cell in cells):
                    rows.append(cells)
            add_table(document, rows)
            continue
        if line.startswith("# "):
            paragraph = document.add_paragraph(style="Title")
            text = line[2:]
        elif line.startswith("## "):
            paragraph = document.add_paragraph(style="Heading 1")
            text = line[3:]
        elif line.startswith("### "):
            paragraph = document.add_paragraph(style="Heading 2")
            text = line[4:]
        elif re.match(r"\d+\. ", line):
            paragraph = document.add_paragraph(style="List Number")
            num_props = element("numPr")
            num_props.extend([element("ilvl", val=0), element("numId", val=number_id)])
            paragraph._p.get_or_add_pPr().append(num_props)
            text = re.sub(r"^\d+\. ", "", line)
        elif line.startswith("- "):
            paragraph = document.add_paragraph(style="List Bullet")
            text = line[2:]
        elif line.startswith("适用版本"):
            paragraph = document.add_paragraph(style="Subtitle")
            text = line
        else:
            paragraph = document.add_paragraph()
            text = line
        if next_page:
            paragraph.paragraph_format.page_break_before = True
            next_page = False
        add_inline(paragraph, text)
    OUTPUT.parent.mkdir(parents=True, exist_ok=True)
    document.save(OUTPUT)
    print(OUTPUT)
    print(f"{len(document.paragraphs)} paragraphs, {len(document.tables)} tables")


if __name__ == "__main__":
    main()
