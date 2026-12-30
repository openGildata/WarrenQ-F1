export function fileName(path: string): string {
  return path.split(/[\\/]/).pop() || path;
}

export type FileKind = "office" | "csv" | "markdown" | "text" | "image" | "pdf" | "html" | "unknown";

export function editable(kind: FileKind): boolean {
  return kind === "office" || kind === "markdown" || kind === "text";
}
