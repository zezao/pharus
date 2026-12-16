import { useCallback, useEffect, useState } from 'preact/hooks';
import { errorMessage, fetchCameras, fetchHealth, fetchLabels } from './api';
import { ConfigView } from './config-view';
import { FramesBrowser } from './frames';
import { FrameDetailView } from './frame-detail';
import { LatestView } from './latest';
import type { CameraSummary, FrameSummary, Health } from './types';
import { buildFramesHash, parseHash, type Route } from './url';

type Theme = 'light' | 'dark';

export interface LogoMarkProps {
  variant?: 'contained' | 'light' | 'adaptive';
  className?: string;
}

export function LogoMark({ variant = 'contained', className }: LogoMarkProps) {
  return (
    <svg
      viewBox="0 0 128 128"
      className={`logo-mark logo-mark--${variant} ${className ?? ''}`}
      role="img"
      aria-label="Pharus Bounding-Box Beacon logo"
    >
      <title>Pharus Bounding-Box Beacon</title>
      <rect width="128" height="128" className="logo-bg" />
      <path
        d="M22 44V22H44"
        fill="none"
        strokeWidth="7"
        strokeLinecap="square"
        className="logo-structure-stroke"
      />
      <path
        d="M84 22H106V44"
        fill="none"
        strokeWidth="7"
        strokeLinecap="square"
        className="logo-structure-stroke"
      />
      <path
        d="M22 84V106H44"
        fill="none"
        strokeWidth="7"
        strokeLinecap="square"
        className="logo-structure-stroke"
      />
      <path
        d="M84 106H106V84"
        fill="none"
        strokeWidth="7"
        strokeLinecap="square"
        className="logo-structure-stroke"
      />
      <polygon points="64,31 49,43 79,43" className="logo-structure-fill" />
      <rect x="59" y="46" width="10" height="11" className="logo-beacon-fill" />
      <rect x="48" y="60" width="32" height="6" className="logo-structure-fill" />
      <polygon points="56,69 72,69 75,106 53,106" className="logo-beacon-fill" />
      <polygon points="72,48 108,38 108,65 72,56" className="logo-beacon-fill" />
    </svg>
  );
}

function SunIcon() {
  return (
    <svg
      width="15"
      height="15"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <circle cx="12" cy="12" r="4" />
      <path d="M12 2v2" />
      <path d="M12 20v2" />
      <path d="m4.93 4.93 1.41 1.41" />
      <path d="m17.66 17.66 1.41 1.41" />
      <path d="M2 12h2" />
      <path d="M20 12h2" />
      <path d="m6.34 17.66-1.41 1.41" />
      <path d="m19.07 4.93-1.41 1.41" />
    </svg>
  );
}

function MoonIcon() {
  return (
    <svg
      width="15"
      height="15"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z" />
    </svg>
  );
}

function initialTheme(): Theme {
  try {
    const stored = window.localStorage.getItem('pharus-theme');
    if (stored === 'light' || stored === 'dark') {
      return stored;
    }
  } catch {
    // Ignore storage access failures and use the dark-first default.
  }
  return 'dark';
}

function formatCount(value: number): string {
  try {
    return value.toLocaleString('en-US');
  } catch {
    return String(value);
  }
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

  const navigate = useCallback((hash: string) => {
    const normalized = hash.startsWith('#') ? hash : `#${hash}`;
    if (window.location.hash === normalized) {
      setRoute(parseHash(normalized));
      return;
    }
    window.location.hash = normalized;
  }, []);

  const toggleTheme = () => {
    setTheme((current) => (current === 'light' ? 'dark' : 'light'));
  };

  const framesActive = route.name === 'frames' || route.name === 'frame-detail';
  const latestActive = route.name === 'latest';
  const configActive = route.name === 'config';

  const healthOk = health?.status === 'ok';
  const statusLabel = healthLoading
    ? 'Checking index…'
    : healthError
      ? 'Index unavailable'
      : health
        ? healthOk
          ? 'Index healthy'
          : `Index ${health.status}`
        : 'Index unavailable';
  const statusClass = healthLoading
    ? 'is-pending'
    : healthError || !healthOk
      ? 'is-error'
      : 'is-ok';

  return (
    <div className="app-shell">
      <header className="topbar">
        <div className="container topbar-inner">
          <div className="topbar-left">
            <a href="#/frames" className="brand">
              <LogoMark variant="contained" className="brand-logo" />
              <span className="brand-name">Pharus</span>
              <span className="brand-ver">{health ? `v${health.version}` : 'v—'}</span>
            </a>
            <nav className="nav" aria-label="Primary navigation">
              <a
                href="#/frames"
                className="nav-link"
                aria-current={framesActive ? 'page' : undefined}
              >
                Frames
              </a>
              <a
                href="#/latest"
                className="nav-link"
                aria-current={latestActive ? 'page' : undefined}
              >
                Latest
              </a>
              <a
                href="#/config"
                className="nav-link"
                aria-current={configActive ? 'page' : undefined}
              >
                Config
              </a>
            </nav>
          </div>
          <div className="topbar-right">
            {health ? (
              <div className="health-totals" aria-label="SQLite index totals">
                <span>{formatCount(health.frames)} frames</span>
                <span>{formatCount(health.detections)} detections</span>
              </div>
            ) : null}
            <span
              className={`status-badge ${statusClass}`}
              role="status"
              title={healthError ?? undefined}
            >
              <span className="status-dot" aria-hidden="true" />
              <span>{statusLabel}</span>
            </span>
            <button
              type="button"
              className="icon-btn theme-toggle"
              onClick={toggleTheme}
              aria-label={`Switch to ${theme === 'light' ? 'dark' : 'light'} theme`}
              title="Toggle theme"
            >
              {theme === 'dark' ? <SunIcon /> : <MoonIcon />}
            </button>
          </div>
        </div>
      </header>

      {healthError ? (
        <div className="shell-banner" role="alert">
          API/index unavailable: {healthError}
        </div>
      ) : null}

      {route.name === 'frames' ? (
        <FramesBrowser
          state={route.state}
          cameras={cameras}
          labels={labels}
          optionsError={optionsError}
          onNavigate={navigate}
          onResultFrames={setResultFrames}
        />
      ) : route.name === 'frame-detail' ? (
        <FrameDetailView
          id={route.id}
          resultFrames={resultFrames}
          backHash={buildFramesHash(route.state)}
          context={route.state}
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
      ) : route.name === 'config' ? (
        <ConfigView />
      ) : (
        <main className="container main-wrap">
          <section className="empty-state">
            <div>
              <h2>Page not found</h2>
              <p>The requested UI route is not available.</p>
            </div>
            <a href="#/frames" className="btn btn-primary">
              Open frames browser
            </a>
          </section>
        </main>
      )}
    </div>
  );
}
