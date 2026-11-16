# Web preview of the UI (no Tauri backend). Build first: `pnpm exec vite build`, then docker build.
FROM nginx:alpine
COPY dist /usr/share/nginx/html
EXPOSE 80
