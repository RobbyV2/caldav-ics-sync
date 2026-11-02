import eslint from '@eslint/js'
import { defineConfig } from 'eslint/config'
import tseslint from 'typescript-eslint'

export default defineConfig(
  {
    ignores: [
      '.next/**',
      'node_modules/**',
      'target/**',
      'out/**',
      'public/windows-ui/**',
      '.remember/**',
    ],
  },
  eslint.configs.recommended,
  tseslint.configs.recommended
)
