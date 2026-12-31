import '../platform';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { EqualizerApp } from './EqualizerApp';

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <EqualizerApp />
  </StrictMode>
);
