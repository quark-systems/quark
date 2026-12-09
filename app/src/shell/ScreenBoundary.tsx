// A screen that throws while rendering shows what failed in its place; without this React
// unmounts the whole app and the window goes blank. Moving to another screen tries again.
import React from "react";

interface Props { resetKey: string; children: React.ReactNode }
interface State { error: Error | null; key: string }

export class ScreenBoundary extends React.Component<Props, State> {
  state: State = { error: null, key: this.props.resetKey };

  static getDerivedStateFromError(error: Error): Partial<State> {
    return { error };
  }

  static getDerivedStateFromProps(props: Props, state: State): Partial<State> | null {
    return props.resetKey !== state.key ? { error: null, key: props.resetKey } : null;
  }

  componentDidCatch(error: Error, info: React.ErrorInfo) {
    console.error("screen failed to render", error, info.componentStack);
  }

  render() {
    const { error } = this.state;
    if (!error) return this.props.children;
    return (
      <div className="unavailable" role="alert" data-testid="screen-error">
        <div className="u-title">This screen hit an error</div>
        <div className="faint">{error.message}</div>
        <button type="button" onClick={() => this.setState({ error: null })}>Try again</button>
      </div>
    );
  }
}
