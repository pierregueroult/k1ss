import tailwindcss from '@tailwindcss/vite'
import { tanstackRouter } from '@tanstack/router-plugin/vite'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

const target = process.env.K1SS_API_TARGET ?? 'http://127.0.0.1:5477'

export default defineConfig({
  server: {
    proxy: {
      '/api': { target },
      '/git': { target },
    },
  },
  plugins: [
    tanstackRouter({ target: 'react', autoCodeSplitting: true }),
    react(),
    tailwindcss(),
  ],
})
