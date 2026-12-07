import { describe, expect, it } from "vitest";
import markdown from "../docs/user-guide.md?raw";
import { createHelpGuide, parseGuideInline, parseGuideMarkdown } from "./helpGuideContent";

describe("bundled user guide", () => {
  it("loads on early macOS 12 WebKit without Array.prototype.at", () => {
    const original = Object.getOwnPropertyDescriptor(Array.prototype, "at");
    let guide: ReturnType<typeof createHelpGuide> | undefined;
    try {
      Object.defineProperty(Array.prototype, "at", { configurable: true, value: undefined });
      guide = createHelpGuide(markdown);
    } finally {
      if (original) Object.defineProperty(Array.prototype, "at", original);
      else Reflect.deleteProperty(Array.prototype, "at");
    }
    expect(guide?.sections).toHaveLength(5);
    expect(guide?.introduction).not.toHaveLength(0);
  });

  it("keeps file transfer instructions and adds the remote control section", () => {
    const guide = createHelpGuide(markdown);
    expect(guide.title).toBe("FileMaster 使用说明");
    expect(guide.sections.map((section) => section.id)).toEqual(["install", "send", "operations", "remote", "troubleshooting"]);
    const send = guide.sections.find((section) => section.id === "send");
    expect(send?.blocks.find((block) => block.kind === "list" && block.ordered)).toMatchObject({ start: 1, items: expect.any(Array) });
    const steps = send?.blocks.find((block) => block.kind === "list");
    expect(steps?.kind === "list" && steps.items).toHaveLength(5);
    const operations = guide.sections.find((section) => section.id === "operations");
    expect(operations?.blocks.find((block) => block.kind === "table")).toMatchObject({ headers: ["想做什么", "怎么操作"], rows: expect.any(Array) });
    const install = JSON.stringify(guide.sections.find((section) => section.id === "install"));
    expect(install).toContain("连接使用两端可达的 IPv4 地址");
    expect(install).toContain("「显示公网出口 IP」默认关闭");
    expect(install).toContain("ipify");
    const remote = guide.sections.find((section) => section.id === "remote");
    expect(JSON.stringify(remote)).toContain("不再输入独立密码");
    expect(JSON.stringify(remote)).toContain("屏幕录制");
    expect(JSON.stringify(remote)).toContain("辅助功能");
    expect(JSON.stringify(remote)).toContain("发送文字并粘贴");
    expect(JSON.stringify(guide)).not.toContain("pagebreak");
    expect(JSON.stringify(guide)).not.toContain("Authoring skill");
  });

  it("keeps multiline comments out of the visible help without losing following content", () => {
    const blocks = parseGuideMarkdown("## 1 安装并打开\n\n正文\n换行\n\n<!-- pagebreak\nnot visible -->\n\n后文");
    expect(blocks).toEqual([
      { kind: "heading", level: 2, text: "1 安装并打开" },
      { kind: "paragraph", text: "正文 换行" },
      { kind: "paragraph", text: "后文" },
    ]);
  });

  it("preserves ordered-list numbering and separates adjacent bullet lists", () => {
    expect(parseGuideMarkdown("3. 继续\n4. 完成\n- 留意提醒")).toEqual([
      { kind: "list", ordered: true, start: 3, items: ["继续", "完成"] },
      { kind: "list", ordered: false, start: 1, items: ["留意提醒"] },
    ]);
  });

  it("treats HTML and unsupported Markdown as inert text and code as literal content", () => {
    const text = '<img src="x" onerror="alert(1)"> [链接](javascript:alert(1))';
    expect(parseGuideMarkdown(text)).toEqual([{ kind: "paragraph", text }]);
    expect(parseGuideInline("点击 **确认发送**，地址 `192.0.2.25`，`**字面量**`" )).toEqual([
      { kind: "text", text: "点击 " },
      { kind: "strong", text: "确认发送" },
      { kind: "text", text: "，地址 " },
      { kind: "code", text: "192.0.2.25" },
      { kind: "text", text: "，" },
      { kind: "code", text: "**字面量**" },
    ]);
  });
});
