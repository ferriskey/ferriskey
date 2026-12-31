// Each icon is a 12 by 12 grid: one path per colour, drawn as unit squares.
export const OBJECT_ICON_LAYERS = {
  client: [
    { fill: '#2E9B5B', d: 'M0 0h12v1h-12zM0 1h1v1h-1zM2 1h1v1h-1zM4 1h8v1h-8zM0 2h12v1h-12zM3 4h1v1h-1zM4 5h1v1h-1zM5 6h1v1h-1zM4 7h1v1h-1zM3 8h1v1h-1zM6 8h4v1h-4z' },
    { fill: '#17603A', d: 'M0 3h1v1h-1zM11 3h1v1h-1zM0 4h1v1h-1zM11 4h1v1h-1zM0 5h1v1h-1zM11 5h1v1h-1zM0 6h1v1h-1zM11 6h1v1h-1zM0 7h1v1h-1zM11 7h1v1h-1zM0 8h1v1h-1zM11 8h1v1h-1zM0 9h1v1h-1zM11 9h1v1h-1zM0 10h12v1h-12z' },
    { fill: '#D3EFDD', d: 'M1 3h10v1h-10zM1 4h2v1h-2zM4 4h7v1h-7zM1 5h3v1h-3zM5 5h6v1h-6zM1 6h4v1h-4zM6 6h5v1h-5zM1 7h3v1h-3zM5 7h6v1h-6zM1 8h2v1h-2zM4 8h2v1h-2zM10 8h1v1h-1zM1 9h10v1h-10z' },
    { fill: '#FFFFFF', d: 'M1 1h1v1h-1zM3 1h1v1h-1z' },
  ],
  mobile: [
    { fill: '#3D5DF0', d: 'M4 2h3v1h-3zM4 3h4v1h-4zM4 4h4v1h-4zM6 6h1v1h-1zM5 7h3v1h-3zM6 8h1v1h-1z' },
    { fill: '#2437A8', d: 'M2 0h8v1h-8zM2 1h1v1h-1zM10 1h1v1h-1zM2 2h1v1h-1zM9 2h2v1h-2zM2 3h1v1h-1zM10 3h1v1h-1zM2 4h1v1h-1zM10 4h1v1h-1zM2 5h1v1h-1zM10 5h1v1h-1zM2 6h1v1h-1zM10 6h1v1h-1zM2 7h1v1h-1zM10 7h1v1h-1zM2 8h1v1h-1zM10 8h1v1h-1zM2 9h1v1h-1zM10 9h1v1h-1zM2 10h3v1h-3zM7 10h3v1h-3zM3 11h6v1h-6z' },
    { fill: '#D9E0FD', d: 'M3 1h7v1h-7zM3 2h1v1h-1zM7 2h2v1h-2zM3 3h1v1h-1zM8 3h2v1h-2zM3 4h1v1h-1zM8 4h2v1h-2zM3 5h7v1h-7zM3 6h3v1h-3zM7 6h3v1h-3zM3 7h2v1h-2zM8 7h2v1h-2zM3 8h3v1h-3zM7 8h3v1h-3zM3 9h7v1h-7z' },
    { fill: '#FFFFFF', d: 'M5 10h2v1h-2z' },
  ],
  service: [
    { fill: '#3D5DF0', d: 'M1 2h2v1h-2zM9 2h2v1h-2zM1 3h10v1h-10zM1 4h7v1h-7zM9 4h2v1h-2zM1 6h10v1h-10zM1 7h7v1h-7zM9 7h2v1h-2zM1 9h10v1h-10zM1 10h7v1h-7zM9 10h2v1h-2z' },
    { fill: '#2437A8', d: 'M1 5h10v1h-10zM1 8h10v1h-10zM3 11h6v1h-6z' },
    { fill: '#A9B8FA', d: 'M3 0h6v1h-6zM1 1h10v1h-10zM3 2h6v1h-6z' },
    { fill: '#FFFFFF', d: 'M8 4h1v1h-1zM8 7h1v1h-1zM8 10h1v1h-1z' },
  ],
  cli: [
    { fill: '#4A5160', d: 'M1 3h10v1h-10zM1 4h1v1h-1zM3 4h8v1h-8zM1 5h3v1h-3zM5 5h6v1h-6zM1 6h4v1h-4zM6 6h5v1h-5zM1 7h3v1h-3zM5 7h6v1h-6zM1 8h1v1h-1zM3 8h2v1h-2zM8 8h3v1h-3zM1 9h10v1h-10z' },
    { fill: '#23272F', d: 'M0 0h12v1h-12zM0 1h1v1h-1zM11 1h1v1h-1zM0 2h12v1h-12zM0 3h1v1h-1zM11 3h1v1h-1zM0 4h1v1h-1zM11 4h1v1h-1zM0 5h1v1h-1zM11 5h1v1h-1zM0 6h1v1h-1zM11 6h1v1h-1zM0 7h1v1h-1zM11 7h1v1h-1zM0 8h1v1h-1zM11 8h1v1h-1zM0 9h1v1h-1zM11 9h1v1h-1zM0 10h12v1h-12z' },
    { fill: '#C9CED8', d: 'M1 1h10v1h-10z' },
    { fill: '#FFFFFF', d: 'M2 4h1v1h-1zM4 5h1v1h-1zM5 6h1v1h-1zM4 7h1v1h-1zM2 8h1v1h-1zM5 8h3v1h-3z' },
  ],
  role: [
    { fill: '#E0A32E', d: 'M3 0h4v1h-4zM2 1h1v1h-1zM7 1h2v1h-2zM1 2h1v1h-1zM8 2h2v1h-2zM1 3h1v1h-1zM8 3h2v1h-2zM1 4h1v1h-1zM8 4h2v1h-2zM2 5h1v1h-1zM7 5h2v1h-2zM3 6h4v1h-4zM4 7h2v1h-2zM4 8h3v1h-3zM4 9h2v1h-2zM4 10h4v1h-4z' },
    { fill: '#94640A', d: 'M4 2h2v1h-2zM3 3h4v1h-4zM4 4h2v1h-2zM6 7h1v1h-1zM7 8h1v1h-1zM6 9h1v1h-1zM8 10h1v1h-1zM4 11h3v1h-3z' },
    { fill: '#F7DC9B', d: 'M3 1h4v1h-4zM2 2h2v1h-2zM6 2h2v1h-2zM2 3h1v1h-1zM2 4h2v1h-2zM6 4h2v1h-2zM3 5h4v1h-4z' },
  ],
  organization: [
    { fill: '#7A5AE0', d: 'M2 1h6v1h-6zM2 2h1v1h-1zM4 2h2v1h-2zM7 2h2v1h-2zM2 3h6v1h-6zM2 4h1v1h-1zM4 4h2v1h-2zM7 4h5v1h-5zM2 5h6v1h-6zM9 5h2v1h-2zM2 6h1v1h-1zM4 6h2v1h-2zM7 6h4v1h-4zM2 7h6v1h-6zM9 7h2v1h-2zM2 8h1v1h-1zM4 8h2v1h-2zM7 8h5v1h-5zM2 9h2v1h-2zM6 9h2v1h-2zM9 9h2v1h-2zM2 10h2v1h-2zM6 10h6v1h-6z' },
    { fill: '#4A2FA6', d: 'M2 0h6v1h-6zM8 3h4v1h-4zM4 9h2v1h-2zM4 10h2v1h-2zM0 11h12v1h-12z' },
    { fill: '#E4DCFB', d: 'M3 2h1v1h-1zM6 2h1v1h-1zM3 4h1v1h-1zM6 4h1v1h-1zM8 5h1v1h-1zM11 5h1v1h-1zM3 6h1v1h-1zM6 6h1v1h-1zM8 7h1v1h-1zM3 8h1v1h-1zM6 8h1v1h-1zM8 9h1v1h-1zM11 9h1v1h-1z' },
  ],
  scope: [
    { fill: '#D6477F', d: 'M1 1h6v1h-6zM1 2h1v1h-1zM4 2h4v1h-4zM1 3h1v1h-1zM4 3h5v1h-5zM1 4h10v1h-10zM1 5h3v1h-3zM8 5h4v1h-4zM2 6h9v1h-9zM3 7h3v1h-3zM8 7h2v1h-2zM4 8h5v1h-5zM5 9h3v1h-3z' },
    { fill: '#8E2350', d: 'M6 10h1v1h-1z' },
    { fill: '#FAD3E1', d: 'M4 5h4v1h-4zM6 7h2v1h-2z' },
    { fill: '#FFFFFF', d: 'M2 2h2v1h-2zM2 3h2v1h-2z' },
  ],
  directory: [
    { fill: '#B9783C', d: 'M5 2h2v1h-2zM0 3h5v1h-5zM7 3h5v1h-5zM0 4h5v1h-5zM7 4h5v1h-5zM0 5h12v1h-12zM0 6h12v1h-12zM0 7h1v1h-1zM4 7h8v1h-8zM0 8h1v1h-1zM4 8h8v1h-8zM0 9h12v1h-12z' },
    { fill: '#7A4A1C', d: 'M5 3h2v1h-2zM5 4h2v1h-2zM0 10h12v1h-12z' },
    { fill: '#E9C79B', d: 'M1 1h10v1h-10zM0 2h5v1h-5zM7 2h5v1h-5z' },
    { fill: '#FFFFFF', d: 'M1 7h3v1h-3zM1 8h3v1h-3z' },
  ],
  webhook: [
    { fill: '#E4572E', d: 'M6 0h3v1h-3zM5 1h3v1h-3zM4 2h3v1h-3zM3 3h3v1h-3zM2 4h7v1h-7zM5 5h5v1h-5zM5 6h4v1h-4zM4 7h3v1h-3zM4 8h2v1h-2zM3 9h2v1h-2zM3 10h1v1h-1z' },
    { fill: '#9A2F12', d: 'M7 7h1v1h-1zM6 8h1v1h-1zM5 9h1v1h-1zM4 10h1v1h-1zM3 11h1v1h-1z' },
    { fill: '#F7B39F', d: 'M2 5h3v1h-3z' },
  ],
  email: [
    { fill: '#D6477F', d: 'M1 4h1v1h-1zM10 4h1v1h-1zM2 5h2v1h-2zM8 5h2v1h-2zM4 6h4v1h-4z' },
    { fill: '#8E2350', d: 'M0 2h12v1h-12zM0 3h1v1h-1zM11 3h1v1h-1zM0 4h1v1h-1zM11 4h1v1h-1zM0 5h1v1h-1zM11 5h1v1h-1zM0 6h1v1h-1zM11 6h1v1h-1zM0 7h1v1h-1zM11 7h1v1h-1zM0 8h1v1h-1zM11 8h1v1h-1zM0 9h1v1h-1zM11 9h1v1h-1zM0 10h12v1h-12z' },
    { fill: '#FAD3E1', d: 'M1 3h10v1h-10zM2 4h8v1h-8zM1 5h1v1h-1zM4 5h4v1h-4zM10 5h1v1h-1zM1 6h3v1h-3zM8 6h3v1h-3zM1 7h10v1h-10zM1 8h10v1h-10zM1 9h10v1h-10z' },
  ],
  portal: [
    { fill: '#1598A6', d: 'M2 1h1v1h-1zM4 1h1v1h-1zM2 3h4v1h-4zM2 4h4v1h-4zM8 4h3v1h-3zM2 5h4v1h-4zM8 6h2v1h-2zM2 7h4v1h-4zM2 8h4v1h-4zM9 8h2v1h-2z' },
    { fill: '#0B5C66', d: 'M0 0h12v1h-12zM0 1h1v1h-1zM11 1h1v1h-1zM0 2h12v1h-12zM0 3h1v1h-1zM11 3h1v1h-1zM0 4h1v1h-1zM11 4h1v1h-1zM0 5h1v1h-1zM11 5h1v1h-1zM0 6h1v1h-1zM11 6h1v1h-1zM0 7h1v1h-1zM11 7h1v1h-1zM0 8h1v1h-1zM11 8h1v1h-1zM0 9h1v1h-1zM10 9h2v1h-2zM0 10h12v1h-12z' },
    { fill: '#C8EEF2', d: 'M6 1h5v1h-5zM1 3h1v1h-1zM6 3h5v1h-5zM1 4h1v1h-1zM6 4h2v1h-2zM1 5h1v1h-1zM6 5h5v1h-5zM1 6h7v1h-7zM10 6h1v1h-1zM1 7h1v1h-1zM6 7h5v1h-5zM1 8h1v1h-1zM6 8h3v1h-3zM1 9h9v1h-9z' },
    { fill: '#FFFFFF', d: 'M1 1h1v1h-1zM3 1h1v1h-1zM5 1h1v1h-1z' },
  ],
  flow: [
    { fill: '#2E9B5B', d: 'M1 0h3v1h-3zM1 1h1v1h-1zM3 1h1v1h-1zM1 2h3v1h-3zM4 6h3v1h-3zM4 7h1v1h-1zM6 7h1v1h-1zM4 8h3v1h-3zM9 9h3v1h-3zM9 10h1v1h-1zM11 10h1v1h-1zM9 11h3v1h-3z' },
    { fill: '#17603A', d: 'M2 3h1v1h-1zM2 4h4v1h-4zM5 5h1v1h-1zM7 7h4v1h-4zM10 8h1v1h-1z' },
    { fill: '#D3EFDD', d: 'M2 1h1v1h-1zM5 7h1v1h-1zM10 10h1v1h-1z' },
  ],
} as const

export type ObjectKind = keyof typeof OBJECT_ICON_LAYERS
