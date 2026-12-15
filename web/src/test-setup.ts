import { afterEach, vi } from 'vitest';
import { cleanup } from '@testing-library/preact';

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  document.documentElement.dataset.theme = '';
  try {
    window.localStorage.clear();
  } catch {
    // Ignore storage errors in the test environment.
  }
  window.history.replaceState(null, '', '/');
  Object.defineProperty(document, 'hidden', { configurable: true, value: false });
});
