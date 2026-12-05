import React from 'react';
import { AlertTriangle, RotateCcw } from 'lucide-react';

interface Props {
  resetKey?: string;
  children: React.ReactNode;
}

interface State {
  error: Error | null;
}

export class PageErrorBoundary extends React.Component<Props, State> {
  state: State = { error: null };

  static getDerivedStateFromError(error: Error): State {
    return { error };
  }

  componentDidUpdate(prevProps: Props) {
    if (this.state.error && prevProps.resetKey !== this.props.resetKey) {
      this.setState({ error: null });
    }
  }

  render() {
    if (this.state.error) {
      return (
        <div className="p-6 rounded-xl bg-white dark:bg-[#111827] border border-red-200 dark:border-red-900/70 space-y-3 text-xs">
          <div className="flex items-center gap-2 text-red-700 dark:text-red-300 font-semibold text-sm">
            <AlertTriangle className="w-4 h-4 shrink-0" />
            <span>Something went wrong while rendering this page</span>
          </div>
          <p className="font-mono text-slate-600 dark:text-slate-300 break-words">
            {this.state.error.message || 'Unexpected UI error'}
          </p>
          <button
            type="button"
            onClick={() => this.setState({ error: null })}
            className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-slate-200 dark:border-slate-700 hover:border-[#1155CB]"
          >
            <RotateCcw className="w-3.5 h-3.5" />
            Retry
          </button>
        </div>
      );
    }
    return this.props.children;
  }
}
