/** dev/modes.html: the app with the plain dev bar, for checking one mode on its own. */
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from './App';
import { DevBar } from './DevBar';
import '@/index.css';

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App bar={<DevBar />} />
  </StrictMode>,
);
