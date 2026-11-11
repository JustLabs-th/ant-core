import { useEffect, useId, useState } from 'react';
import mermaid from 'mermaid';

let ready: string | null = null;

function setup() {
  const dark = document.documentElement.classList.contains('dark');
  const theme = dark ? 'dark' : 'default';
  if (ready !== theme) {
    // strict: no clicks or scripts from the diagram text.
    mermaid.initialize({ startOnLoad: false, securityLevel: 'strict', theme, fontFamily: 'inherit' });
    ready = theme;
  }
}

export function MarkdownMermaid({ source, fallback }: { source: string; fallback: React.ReactNode }) {
  const id = `mmd-${useId().replace(/[^a-zA-Z0-9]/g, '')}`;
  const [svg, setSvg] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    let live = true;
    setup();
    mermaid
      .render(id, source)
      .then(result => live && (setSvg(result.svg), setFailed(false)))
      .catch(() => {
        document.getElementById(`d${id}`)?.remove();
        if (live) setFailed(true);
      });
    return () => {
      live = false;
    };
  }, [id, source]);

  if (failed) return <>{fallback}</>;
  if (!svg) return <div className="my-3 h-40 animate-pulse rounded-lg border bg-muted/30" />;
  return (
    <figure
      className="my-3 flex justify-center overflow-x-auto rounded-lg border p-3 [&_svg]:h-auto [&_svg]:max-w-full"
      aria-label="Diagram"
      dangerouslySetInnerHTML={{ __html: svg }}
    />
  );
}
