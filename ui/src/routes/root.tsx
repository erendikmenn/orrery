import { Link, Outlet } from "@tanstack/react-router";

export function RootLayout() {
  return (
    <div className="flex min-h-screen flex-col">
      <header className="border-b border-line px-6 py-3">
        <Link to="/" className="font-semibold">
          orrery
        </Link>
      </header>
      <main className="flex-1 px-6 py-8">
        <Outlet />
      </main>
    </div>
  );
}
