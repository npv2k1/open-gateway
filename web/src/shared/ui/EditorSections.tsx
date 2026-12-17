import { useEffect, useId, useRef, type ReactNode } from 'react';

type Section = { title: string; content: ReactNode; reveal?: boolean };

export function EditorSections({ sections }: { sections: (Section | false)[] }) {
  const prefix = useId();
  const nav = useRef<HTMLElement>(null);
  const visible = sections.filter((section): section is Section => !!section);
  function jump(id: string) {
    const target = document.getElementById(id);
    if (!target || !nav.current) return;
    target.style.scrollMarginTop = nav.current.offsetHeight + 12 + 'px';
    target.focus({ preventScroll: true });
    target.scrollIntoView({ block: 'start' });
  }
  const revealIndex = visible.findIndex((section) => section.reveal);
  useEffect(() => {
    if (revealIndex >= 0) jump(prefix + revealIndex);
  }, [prefix, revealIndex]);

  return (
    <div className="space-y-5 text-xs">
      <nav
        ref={nav}
        aria-label="Editor sections"
        className="sticky top-0 z-10 -mx-4 flex flex-wrap gap-1 border-b border-divider bg-panel px-3 py-2 sm:-mx-5 sm:px-4"
      >
        {visible.map(({ title }, index) => (
          <button
            key={title}
            type="button"
            aria-controls={prefix + index}
            onClick={() => jump(prefix + index)}
            className="rounded-md px-2 py-2 font-medium text-action-text hover:bg-row-hover focus-visible:ring-2"
          >
            {title}
          </button>
        ))}
      </nav>
      {visible.map(({ title, content }, index) => (
        <section aria-labelledby={prefix + index} key={title} className="space-y-3">
          <h3
            tabIndex={-1}
            id={prefix + index}
            className="text-sm font-semibold focus-visible:outline-blue-500"
          >
            {title}
          </h3>
          {content}
        </section>
      ))}
    </div>
  );
}
