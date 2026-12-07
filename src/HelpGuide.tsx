/// <reference types="vite/client" />
import { useCallback, useEffect, useId, useRef } from "react";
import guideMarkdown from "../docs/user-guide.md?raw";
import { createHelpGuide, parseGuideInline } from "./helpGuideContent";
import type { GuideBlock, HelpGuideSectionId } from "./helpGuideContent";
import { Modal } from "./ui";
import "./help-guide.css";

const guide = createHelpGuide(guideMarkdown);

function Inline({ text }: { text: string }) {
  return parseGuideInline(text).map((part, index) => {
    if (part.kind === "code") return <code key={index}>{part.text}</code>;
    if (part.kind === "strong") return <strong key={index}><Inline text={part.text} /></strong>;
    return part.text;
  });
}

function Blocks({ blocks }: { blocks: GuideBlock[] }) {
  return blocks.map((block, index) => {
    if (block.kind === "heading") {
      return <h4 key={index}><Inline text={block.text} /></h4>;
    }
    if (block.kind === "paragraph") {
      return <p key={index}><Inline text={block.text} /></p>;
    }
    if (block.kind === "list") {
      const items = block.items.map((item, itemIndex) => <li key={itemIndex}><Inline text={item} /></li>);
      return block.ordered ? <ol key={index} start={block.start}>{items}</ol> : <ul key={index}>{items}</ul>;
    }
    return (
      <div className="help-guide__table" key={index}>
        <table>
          <thead><tr>{block.headers.map((cell, cellIndex) => <th scope="col" key={cellIndex}><Inline text={cell} /></th>)}</tr></thead>
          <tbody>{block.rows.map((row, rowIndex) => (
            <tr key={rowIndex}>{row.map((cell, cellIndex) => <td key={cellIndex}><Inline text={cell} /></td>)}</tr>
          ))}</tbody>
        </table>
      </div>
    );
  });
}

export interface HelpGuideProps {
  onClose: () => void;
  initialSection?: HelpGuideSectionId;
}

export function HelpGuide({ onClose, initialSection }: HelpGuideProps) {
  const readingRef = useRef<HTMLDivElement>(null);
  const sectionRefs = useRef(new Map<string, HTMLHeadingElement>());
  const id = useId();
  const jumpTo = useCallback((sectionId: string) => {
    const reading = readingRef.current;
    const target = sectionRefs.current.get(sectionId);
    if (!reading || !target) return;
    const top = reading.scrollTop + target.getBoundingClientRect().top - reading.getBoundingClientRect().top - 20;
    reading.scrollTo({ top: Math.max(0, top), behavior: "auto" });
    target.focus({ preventScroll: true });
  }, []);

  useEffect(() => {
    if (!initialSection) return;
    jumpTo(initialSection);
  }, [initialSection, jumpTo]);

  return (
    <Modal title={guide.title} onClose={onClose} className="help-guide">
      <div className="help-guide__layout">
        <nav className="help-guide__navigation" aria-label="使用帮助目录">
          <p className="help-guide__navigation-label">快速查找</p>
          {guide.sections.map((section) => (
            <button type="button" key={section.id} onClick={() => jumpTo(section.id)} aria-controls={`${id}-${section.id}`}>
              {section.label}
            </button>
          ))}
        </nav>
        <div className="help-guide__reading" ref={readingRef} tabIndex={0} role="region" aria-label="使用说明正文">
          <div className="help-guide__introduction"><Blocks blocks={guide.introduction} /></div>
          {guide.sections.map((section) => (
            <section className="help-guide__section" key={section.id} aria-labelledby={`${id}-${section.id}`}>
              <h3
                id={`${id}-${section.id}`}
                tabIndex={-1}
                ref={(element) => {
                  if (element) sectionRefs.current.set(section.id, element);
                  else sectionRefs.current.delete(section.id);
                }}
              >{section.title}</h3>
              <Blocks blocks={section.blocks} />
            </section>
          ))}
        </div>
      </div>
      <div className="help-guide__footer">
        <button type="button" onClick={onClose}>关闭帮助</button>
      </div>
    </Modal>
  );
}
