import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { errorMessage, fetchCameras, fetchHealth, fetchLabels } from './api';
import { FramesBrowser } from './frames';
import { FrameDetailView } from './frame-detail';
import { LatestView } from './latest';
import type { CameraSummary, FrameSummary, Health } from './types';
import { parseHash, type Route } from './url';

type Theme = 'light' | 'dark';

function initialTheme(): Theme {
  try {
    const stored = window.localStorage.getItem('pharus-theme');
    if (stored === 'light' || stored === 'dark') {
      return stored;
    }
  } catch {
    // Ignore storage access failures and follow the system preference.
  }
  if (
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-color-scheme: dark)').matches
  ) {
    return 'dark';
  }
  return 'light';
}

export function App() {
  const [route, setRoute] = useState<Route>(() => parseHash(window.location.hash));
  const [theme, setTheme] = useState<Theme>(() => initialTheme());
  const [health, setHealth] = useState<Health | null>(null);
  const [healthLoading, setHealthLoading] = useState(true);
  const [healthError, setHealthError] = useState<string | null>(null);
  const [cameras, setCameras] = useState<CameraSummary[]>([]);
  const [labels, setLabels] = useState<string[]>([]);
  const [optionsError, setOptionsError] = useState<string | null>(null);
  const [resultFrames, setResultFrames] = useState<FrameSummary[]>([]);
  const lastFramesHashRef = useRef('#/frames');

  useEffect(() => {
    const handleHashChange = () => {
      setRoute(parseHash(window.location.hash));
    };
    window.addEventListener('hashchange', handleHashChange);
    return () => window.removeEventListener('hashchange', handleHashChange);
  }, []);

  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    try {
      window.localStorage.setItem('pharus-theme', theme);
    } catch {
      // Storage may be unavailable; the theme still applies for this page.
    }
  }, [theme]);

  useEffect(() => {
    const controller = new AbortController();
    setHealthLoading(true);
    fetchHealth(controller.signal)
      .then((nextHealth) => {
        if (controller.signal.aborted) {
          return;
        }
        setHealth(nextHealth);
        setHealthError(null);
        setHealthLoading(false);
      })
      .catch((requestError: unknown) => {
        if (controller.signal.aborted) {
          return;
        }
        setHealthError(errorMessage(requestError));
        setHealthLoading(false);
      });
    return () => controller.abort();
  }, []);

  useEffect(() => {
    const controller = new AbortController();
    fetchCameras(controller.signal)
      .then((response) => {
        if (!controller.signal.aborted) {
          setCameras(response.cameras);
        }
      })
      .catch((requestError: unknown) => {
        if (!controller.signal.aborted) {
          setOptionsError(errorMessage(requestError));
        }
      });
    fetchLabels(controller.signal)
      .then((response) => {
        if (!controller.signal.aborted) {
          setLabels(response.labels);
        }
      })
      .catch((requestError: unknown) => {
        if (!controller.signal.aborted) {
          setOptionsError(errorMessage(requestError));
        }
      });
    return () => controller.abort();
  }, []);

  useEffect(() => {
    if (route.name === 'frames') {
      lastFramesHashRef.current = window.location.hash || '#/frames';
    }
  }, [route]);

  const navigate = useCallback((hash: string) => {
    const normalized = hash.startsWith('#') ? hash : `#${hash}`;
    if (window.location.hash === normalized) {
      setRoute(parseHash(normalized));
      return;
    }
    window.location.hash = normalized;
  }, []);

  const persistFramesHash = useCallback((hash: string) => {
    lastFramesHashRef.current = hash;
  }, []);

  const toggleTheme = () => {
    setTheme((current) => (current === 'light' ? 'dark' : 'light'));
  };

  const framesActive = route.name === 'frames' || route.name === 'frame-detail';
  const latestActive = route.name === 'latest';

  return (
    <div className="app-shell">
      <header className="app-header">
        <div className="brand">
          <span className="brand-mark" aria-hidden="true">
            ◎
          </span>
          <div>
            <h1>Pharus</h1>
            <p className="muted small">Read-only saved detection browser</p>
          </div>
        </div>
        <nav className="app-nav" aria-label="Primary">
          <a href="#/frames" className={framesActive ? 'is-active' : ''} aria-current={framesActive ? 'page' : undefined}>
            Frames
          </a>
          <a href="#/latest" className={latestActive ? 'is-active' : ''} aria-current={latestActive ? 'page' : undefined}>
            Latest saved
          </a>
        </nav>
        <button
          type="button"
          className="button-secondary theme-toggle"
          onClick={toggleTheme}
          aria-label={`Switch to ${theme === 'light' ? 'dark' : 'light'} theme`}
        >
          {theme === 'light' ? 'Dark theme' : 'Light theme'}
        </button>
      </header>

      <section className="health-bar" aria-label="API health">
        {healthLoading ? (
          <span className="status-pill status-pending">Checking API/index health…</span>
        ) : healthError ? (
          <span className="status-pill status-error" role="alert">
            API/index unavailable: {healthError}
          </span>
        ) : health ? (
          <>
            <span className={`status-pill ${health.status === 'ok' ? 'status-ok' : 'status-error'}`}>
              API/index status: {health.status}
            </span>
            <span className="health-stat">Version {health.version}</span>
            <span className="health-stat">Frames {health.frames}</span>
            <span className="health-stat">Detections {health.detections}</span>
          </>
        ) : null}
        <span className="health-note muted small">Read-only · No live video</span>
      </section>

      <main className="app-main">
        {route.name === 'frames' ? (
          <FramesBrowser
            state={route.state}
            cameras={cameras}
            labels={labels}
            optionsError={optionsError}
            onNavigate={navigate}
            onResultFrames={setResultFrames}
            onHashPersisted={persistFramesHash}
          />
        ) : route.name === 'frame-detail' ? (
          <FrameDetailView
            id={route.id}
            resultFrames={resultFrames}
            backHash={lastFramesHashRef.current}
            onNavigate={navigate}
          />
        ) : route.name === 'latest' ? (
          <LatestView
            state={route.state}
            cameras={cameras}
            labels={labels}
            onNavigate={navigate}
            onResultFrames={setResultFrames}
          />
        ) : (
          <section className="panel">
            <div className="state-card">
              <h2>Page not found</h2>
              <p className="muted">The requested UI route is not available.</p>
              <a href="#/frames" className="button-link">
                Open frames browser
              </a>
            </div>
          </section>
        )}
      </main>

      <footer className="app-footer muted small">
        Pharus saved frames. Same-origin only; no live video or camera streaming. Keep the API on
        loopback or behind a trusted authenticated proxy; Pharus has no TLS or auth.
      </footer>
    </div>
  );
}
