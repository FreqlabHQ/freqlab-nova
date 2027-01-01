// Test panel for files: drop files from another app (or the DAW's browser) onto the editor,
// then drag them back out onto a track or show them in the file manager.
import { reportFailure } from "@freqlab/nova-core";
import { useFileDrop, useNova } from "@freqlab/nova-react";
import { useRef, useState, type DragEvent, type PointerEvent } from "react";

/** How far the pointer moves with the button held before a drag starts, in CSS pixels. */
const DRAG_DISTANCE = 4;

export function Files() {
  const client = useNova();
  const [files, setFiles] = useState<string[]>([]);
  const [status, setStatus] = useState("Nothing dropped yet.");
  // Files held over the drop zone: it lights up. The drop itself is taken anywhere on the editor.
  const [over, setOver] = useState(false);
  const onDragOver = (event: DragEvent) => {
    if (event.dataTransfer.types.includes("Files")) setOver(true);
  };
  const onDragLeave = (event: DragEvent) => {
    if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setOver(false);
  };

  useFileDrop((drop) => {
    setFiles((shown) => [...new Set([...drop.paths, ...shown])]);
    setStatus(`${drop.paths.length} dropped at ${Math.round(drop.x)}, ${Math.round(drop.y)}`);
  });

  const choose = () => {
    client.openFile({ multiple: true }).then(
      (paths) => setFiles((shown) => [...new Set([...paths, ...shown])]),
      (error: unknown) => reportFailure("choosing files", error),
    );
  };
  const showPresetFolder = async () => {
    try {
      const { folder } = await client.listUserPresets();
      if (folder) await client.revealPath(folder);
      else setStatus("No preset folder yet.");
    } catch (error) {
      // Not made until a preset is saved.
      setStatus(`Couldn't show the preset folder: ${String(error)}`);
    }
  };

  return (
    <section className="files" aria-label="Files">
      <div className="nova-row">
        <span className="nova-label">Files</span>
        <span className="nova-meta">{status}</span>
        <span className="nova-spacer" />
        <button type="button" className="nova-button" onClick={choose}>
          Choose…
        </button>
        <button type="button" className="nova-button" onClick={() => void showPresetFolder()}>
          Show preset folder
        </button>
      </div>
      <div
        className="file-drop"
        data-over={over || undefined}
        onDragOver={onDragOver}
        onDragLeave={onDragLeave}
        onDrop={() => setOver(false)}
      >
        {files.length === 0 ? (
          <span className="nova-meta">Drop files here (or anywhere on the editor), or use Choose…</span>
        ) : (
          files.map((path) => <FileRow key={path} path={path} onStatus={setStatus} />)
        )}
      </div>
      {files.length > 0 && <span className="nova-meta">Drag a ⠿ name out onto a track or into a folder.</span>}
    </section>
  );
}

function FileRow({ path, onStatus }: { path: string; onStatus: (status: string) => void }) {
  const client = useNova();
  // Where the press was, until the drag starts or the button is let go.
  const press = useRef<{ x: number; y: number } | null>(null);
  const name = path.split(/[\\/]/).pop() ?? path;

  const onPointerDown = (event: PointerEvent) => {
    if (event.button === 0) press.current = { x: event.clientX, y: event.clientY };
  };
  // The drag starts from a move with the button still held, so the system's drag takes over
  // from the press: no HTML drag of the page's own is involved.
  const onPointerMove = (event: PointerEvent) => {
    const start = press.current;
    if (!start || (event.buttons & 1) === 0) return;
    if (Math.hypot(event.clientX - start.x, event.clientY - start.y) < DRAG_DISTANCE) return;
    press.current = null;
    client.dragFiles([path]).then(
      () => onStatus(`Dragging ${name}`),
      (error: unknown) => onStatus(`Couldn't drag ${name}: ${String(error)}`),
    );
  };
  const onPointerUp = () => {
    press.current = null;
  };

  return (
    <div className="nova-row file-row">
      <span
        className="file-handle"
        title="Drag onto a track or into a folder"
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerUp}
      >
        ⠿ {name}
      </span>
      <span className="nova-meta file-path">{path}</span>
      <button
        type="button"
        className="nova-button"
        onClick={() => {
          client.revealPath(path).catch((error: unknown) => onStatus(`Couldn't show ${name}: ${String(error)}`));
        }}
      >
        Show
      </button>
    </div>
  );
}
