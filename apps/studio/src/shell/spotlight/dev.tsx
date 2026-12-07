/**
 * dev/spotlight.html: the app with the plain dev bar and Cmd K mounted, for checking the spotlight
 * and the projects home on their own. The projects home draws its own header, so the dev bar is
 * left out there.
 */
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from '../App';
import { DevBar } from '../DevBar';
import { useRoute } from '../router';
import { Spotlight } from './index';
import '@/index.css';

function Bar() {
  const route = useRoute();
  return route.project ? <DevBar /> : null;
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App bar={<Bar />} overlays={<Spotlight />} />
  </StrictMode>,
);
