import { Link, Outlet } from "@tanstack/react-router";

export function RootLayout() {
  return (
    <div className="flex min-h-screen flex-col bg-white text-slate-900">
      <header className="border-b border-slate-200 px-6 py-3">
        <Link to="/" className="font-semibold tracking-tight">
          orrery
        </Link>
      </header>
      <main className="flex-1 px-6 py-8">
        <Outlet />
      </main>
    </div>
  );
}
