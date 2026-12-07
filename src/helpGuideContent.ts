export type GuideBlock =
  | { kind: "heading"; level: number; text: string }
  | { kind: "paragraph"; text: string }
  | { kind: "list"; ordered: boolean; start: number; items: string[] }
  | { kind: "table"; headers: string[]; rows: string[][] };

export type GuideInline = {
  kind: "text" | "strong" | "code";
  text: string;
};

export type HelpGuideSectionId =
  | "install"
  | "send"
  | "operations"
  | "remote"
  | "troubleshooting";

export interface GuideSection {
  id: string;
  title: string;
  label: string;
  blocks: GuideBlock[];
}

const sectionNames: Record<string, { id: HelpGuideSectionId; label: string }> = {
  安装并打开: { id: "install", label: "安装" },
  五步传文件: { id: "send", label: "五步传文件" },
  常用操作: { id: "operations", label: "常用操作" },
  远程控制: { id: "remote", label: "远程控制" },
  遇到问题: { id: "troubleshooting", label: "遇到问题" },
};

const heading = /^(#{1,6})\s+(.+)$/;
const listItem = /^(?:(\d+)\.\s+|[-*]\s+)(.+)$/;
const tableRow = (line: string) =>
  line.replace(/^\|/, "").replace(/\|$/, "").split("|").map((cell) => cell.trim());
const isTableDivider = (line: string) =>
  line.startsWith("|") && tableRow(line).every((cell) => /^:?-{3,}:?$/.test(cell));

// This is the small, inert Markdown subset used by the bundled user guide.
// Every text value is rendered as a React text node, never as HTML.
export function parseGuideMarkdown(markdown: string): GuideBlock[] {
  const lines = markdown.replace(/<!--[\s\S]*?-->/g, "").split(/\r?\n/).map((line) => line.trim());
  const blocks: GuideBlock[] = [];
  let index = 0;
  while (index < lines.length) {
    const line = lines[index];
    if (!line) {
      index += 1;
      continue;
    }
    const title = heading.exec(line);
    if (title) {
      blocks.push({ kind: "heading", level: title[1].length, text: title[2] });
      index += 1;
      continue;
    }
    if (line.startsWith("|") && isTableDivider(lines[index + 1] ?? "")) {
      const headers = tableRow(line);
      const rows: string[][] = [];
      index += 2;
      while (index < lines.length && lines[index].startsWith("|")) {
        rows.push(tableRow(lines[index]));
        index += 1;
      }
      blocks.push({ kind: "table", headers, rows });
      continue;
    }
    const firstItem = listItem.exec(line);
    if (firstItem) {
      const ordered = firstItem[1] !== undefined;
      const items: string[] = [];
      const start = ordered ? Number(firstItem[1]) : 1;
      while (index < lines.length) {
        const item = listItem.exec(lines[index]);
        if (!item || (item[1] !== undefined) !== ordered) break;
        items.push(item[2]);
        index += 1;
      }
      blocks.push({ kind: "list", ordered, start, items });
      continue;
    }
    const paragraph = [line];
    index += 1;
    while (index < lines.length && lines[index]) {
      if (heading.test(lines[index]) || listItem.test(lines[index])) break;
      if (lines[index].startsWith("|") && isTableDivider(lines[index + 1] ?? "")) break;
      paragraph.push(lines[index]);
      index += 1;
    }
    blocks.push({ kind: "paragraph", text: paragraph.join(" ") });
  }
  return blocks;
}

export function parseGuideInline(text: string): GuideInline[] {
  const tokens: GuideInline[] = [];
  const pattern = /`([^`]+)`|\*\*([^*]+)\*\*/g;
  let from = 0;
  for (const match of text.matchAll(pattern)) {
    const at = match.index;
    if (at > from) tokens.push({ kind: "text", text: text.slice(from, at) });
    tokens.push({ kind: match[1] !== undefined ? "code" : "strong", text: match[1] ?? match[2] });
    from = at + match[0].length;
  }
  if (from < text.length) tokens.push({ kind: "text", text: text.slice(from) });
  return tokens;
}

export function createHelpGuide(markdown: string) {
  let title = "FileMaster 使用说明";
  const introduction: GuideBlock[] = [];
  const sections: GuideSection[] = [];
  for (const block of parseGuideMarkdown(markdown)) {
    if (block.kind === "heading" && block.level === 1 && !sections.length) {
      title = block.text;
    } else if (block.kind === "heading" && block.level === 2) {
      const label = block.text.replace(/^\d+[.、]?\s*/, "");
      const known = sectionNames[label];
      sections.push({
        id: known?.id ?? `section-${sections.length + 1}`,
        title: block.text,
        label: known?.label ?? label,
        blocks: [],
      });
    } else {
      (sections[sections.length - 1]?.blocks ?? introduction).push(block);
    }
  }
  return { title, introduction, sections };
}
