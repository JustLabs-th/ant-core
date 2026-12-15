import { Component, type ReactNode } from 'react';
import { notifyError } from '@/lib/notifications';
export class UiErrorBoundary extends Component<{children:ReactNode},{failed:boolean}> {
  state={failed:false};
  static getDerivedStateFromError(){return {failed:true};}
  componentDidCatch(){notifyError('Interface','UI render failure','ui');}
  render(){
    if(!this.state.failed)return this.props.children;
    return <main className="flex h-svh flex-col items-center justify-center gap-3 p-6 text-center">
      <h1 className="text-lg font-semibold">The interface could not render</h1>
      <p className="max-w-sm text-sm text-muted-foreground">Reopen the interface to recover. Unsaved drafts may be lost. Existing agent work is not automatically resent.</p>
      <button type="button" onClick={()=>this.setState({failed:false})} className="rounded-md border px-3 py-2 text-sm hover:bg-muted">Reopen interface</button>
    </main>;
  }
}
