// Inside Orchid's own window (WebView2) rather than a normal browser.
export const isDesktopWindow = (): boolean =>
  typeof window !== 'undefined' && !!(window as unknown as { chrome?: { webview?: unknown } }).chrome?.webview;
