import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import React from "react";
import ReactDOM from "react-dom/client";
import "./miniapp.css";
import { MiniApp, type MiniAppProps } from "./MiniApp";
import { bootstrapTelegramWebApp } from "./telegram";

export function createMiniAppQueryClient() {
  return new QueryClient({
    defaultOptions: {
      queries: {
        retry: false,
        networkMode: "always",
        refetchOnWindowFocus: true,
        refetchIntervalInBackground: false,
      },
    },
  });
}

export function mountMiniApp(rootElement: HTMLElement, win: Window = window, appProps?: MiniAppProps) {
  bootstrapTelegramWebApp(win);
  const queryClient = createMiniAppQueryClient();
  const reactRoot = ReactDOM.createRoot(rootElement);
  reactRoot.render(
    <React.StrictMode>
      <QueryClientProvider client={queryClient}>
        <MiniApp {...appProps} />
      </QueryClientProvider>
    </React.StrictMode>,
  );
  return reactRoot;
}

const root = document.getElementById("root");
if (root) {
  mountMiniApp(root);
}
