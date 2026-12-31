import js from '@eslint/js'
import i18next from 'eslint-plugin-i18next'
import reactHooks from 'eslint-plugin-react-hooks'
import reactRefresh from 'eslint-plugin-react-refresh'
import globals from 'globals'
import tseslint from 'typescript-eslint'

const outOfScopeForTranslation = [
  'src/lib/i18n/**',
  'src/lib/builder-core/**',
  'src/lib/builder-mjml/**',
  'src/lib/builder-portal/**',
  '**/*.test.{ts,tsx}',
  '**/*.spec.{ts,tsx}',
]

// Overriding `callees` replaces the plugin default wholesale, so the default list is restated
// here. `translate` is the non-hook entry point of src/lib/i18n, used where no component is in
// scope; without it every key it is given would be reported as an untranslated literal.
const translationCallees = ['i18n(ext)?', 't', 'translate']

const technicalCallees = [
  'require',
  'addEventListener',
  'removeEventListener',
  'postMessage',
  'getElementById',
  'dispatch',
  'commit',
  'includes',
  'indexOf',
  'endsWith',
  'startsWith',
]

const technicalJsxAttributes = [
  'className',
  'styleName',
  'style',
  'type',
  'key',
  'id',
  'width',
  'height',
  'to',
  'href',
  'src',
  'name',
  'method',
  'role',
  'variant',
  'size',
  'side',
  'align',
  'tone',
  'kind',
  'tab',
  'target',
  'rel',
  'htmlFor',
  'autoComplete',
  'inputMode',
  'orientation',
  'position',
  'mode',
  'layout',
  'dataKey',
  'path',
  'storageKey',
  'defaultTheme',
  'fill',
  'stroke',
  'strokeDasharray',
  'data-.*',
  'aria-controls',
  'aria-labelledby',
  'aria-describedby',
  'aria-haspopup',
  'aria-hidden',
  'aria-current',
]

const technicalObjectProperties = [
  '[A-Z_-]+',
  'key',
  'id',
  'type',
  'path',
  'to',
  'href',
  'className',
  'variant',
  'tone',
  'kind',
  'color',
  'fill',
  'background',
  'border',
  'padding',
]

export default tseslint.config(
  { ignores: ['dist', 'src/api/api.client.ts', 'src/api/api.tanstack.ts'] },
  {
    extends: [js.configs.recommended, ...tseslint.configs.recommended],
    files: ['**/*.{ts,tsx}'],
    languageOptions: {
      ecmaVersion: 2020,
      globals: globals.browser,
    },
    plugins: {
      'react-hooks': reactHooks,
      'react-refresh': reactRefresh,
    },
    rules: {
      ...reactHooks.configs.recommended.rules,
      semi: ['error', 'never'],
      quotes: ['error', 'single'],
      'jsx-quotes': ['error', 'prefer-single'],
      '@typescript-eslint/no-namespace': 'off',
      '@typescript-eslint/consistent-type-imports': [
        'error',
        { fixStyle: 'separate-type-imports' },
      ],
      'react-refresh/only-export-components': ['warn', { allowConstantExport: true }],
    },
  },
  {
    files: ['src/**/*.{ts,tsx}'],
    ignores: outOfScopeForTranslation,
    plugins: {
      i18next,
    },
    rules: {
      'i18next/no-literal-string': [
        'error',
        {
          framework: 'react',
          mode: 'jsx-only',
          callees: {
            exclude: [...translationCallees, ...technicalCallees],
          },
          'jsx-attributes': {
            exclude: technicalJsxAttributes,
          },
          'object-properties': {
            exclude: technicalObjectProperties,
          },
        },
      ],
    },
  },
  {
    files: ['src/pages/authentication/**/*.tsx'],
    rules: {
      'no-restricted-syntax': [
        'error',
        {
          selector:
            "JSXOpeningElement[name.name='form']:not(:has(JSXAttribute[name.name='method'][value.value='post']))",
          message:
            "A form on an authentication page needs method='post': a submit that skips the React handler would otherwise send its fields in the URL.",
        },
      ],
    },
  }
)
