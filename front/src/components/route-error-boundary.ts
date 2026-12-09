import { Component, type ReactNode } from 'react'

interface RouteErrorBoundaryProps {
  resetKey: string
  fallback: ReactNode
  children: ReactNode
}

interface RouteErrorBoundaryState {
  failed: boolean
  resetKey: string
}

export class RouteErrorBoundary extends Component<RouteErrorBoundaryProps, RouteErrorBoundaryState> {
  state: RouteErrorBoundaryState = { failed: false, resetKey: this.props.resetKey }

  static getDerivedStateFromError(): Partial<RouteErrorBoundaryState> {
    return { failed: true }
  }

  static getDerivedStateFromProps(
    props: RouteErrorBoundaryProps,
    state: RouteErrorBoundaryState
  ): RouteErrorBoundaryState | null {
    if (props.resetKey === state.resetKey) return null

    return { failed: false, resetKey: props.resetKey }
  }

  render() {
    return this.state.failed ? this.props.fallback : this.props.children
  }
}
