/** Only the current directory request may change the visible data or loading state. */
export class DirectoryRequestEpoch {
  private generation = 0;
  begin(): number { return ++this.generation; }
  current(): number { return this.generation; }
  invalidate(): void { ++this.generation; }
  isCurrent(request: number): boolean { return request === this.generation; }
}
