import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from '@/shell/App';
import { Overlays } from '@/shell/Overlays';
import { TopBar } from '@/shell/TopBar';
import './index.css';

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App bar={<TopBar />} overlays={<Overlays />} />
  </StrictMode>,
);
