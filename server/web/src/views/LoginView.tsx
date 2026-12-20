import { type FormEvent, useState } from "react";
import { DashboardApiError } from "../api";
import { Button } from "../components/ui/button";
import { Input } from "../components/ui/input";
import { useLogin } from "../hooks/queries";

const errorMessage = (error: Error) =>
  error instanceof DashboardApiError && error.code === "invalid_token" ? "That token was not accepted. Check it and try again." : error.message;

/** Shown instead of the dashboard when a remote client has no valid session. The token lives only in this component's state. */
export function LoginView() {
  const [token, setToken] = useState("");
  const { mutate, isPending, error } = useLogin();

  const onSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (isPending || !token) return;
    mutate(token);
  };

  return (
    <main className="mx-auto flex min-h-screen w-full max-w-sm flex-col justify-center gap-6 px-4 py-8">
      <header className="flex flex-col gap-1">
        <h1 className="text-2xl font-semibold tracking-tight">Refract dashboard</h1>
        <p className="text-sm text-muted-foreground">Log in with the Refract MCP token to continue.</p>
      </header>
      <form onSubmit={onSubmit} className="flex flex-col gap-3">
        <label htmlFor="login-token" className="text-[0.8125rem] font-medium text-muted-foreground">
          MCP token
        </label>
        <Input
          id="login-token"
          name="token"
          type="password"
          autoComplete="current-password"
          value={token}
          onChange={(event) => setToken(event.target.value)}
          aria-invalid={error ? true : undefined}
          aria-describedby={error ? "login-error" : undefined}
        />
        {error && (
          <p id="login-error" role="alert" className="text-sm text-destructive">
            {errorMessage(error)}
          </p>
        )}
        <Button type="submit" disabled={isPending}>
          {isPending ? "Logging in..." : "Log in"}
        </Button>
      </form>
    </main>
  );
}
