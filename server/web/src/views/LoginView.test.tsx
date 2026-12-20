import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { DashboardApiError } from "../api";
import { deferred } from "../test/async";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
import { LoginView } from "./LoginView";

const api = vi.hoisted(() => ({ login: vi.fn() }));
vi.mock("../api", async (importOriginal) => ({ ...(await importOriginal<typeof import("../api")>()), ...api }));

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

const renderLogin = () => render(<LoginView />, { wrapper: createQueryWrapper(createTestQueryClient()) });
const field = () => screen.getByLabelText("MCP token") as HTMLInputElement;
const submit = () => fireEvent.click(screen.getByRole("button", { name: /^Log\s?in|^Logging in/ }));

it("renders one labeled password field that password managers recognize, and a submit button", () => {
  renderLogin();
  expect(screen.getByRole("heading", { level: 1, name: "Refract dashboard" })).toBeInTheDocument();
  expect(field()).toHaveAttribute("type", "password");
  expect(field()).toHaveAttribute("autocomplete", "current-password");
  expect(screen.getByRole("button", { name: "Log in" })).toHaveAttribute("type", "submit");
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});

it("posts the typed token once on submit", async () => {
  api.login.mockResolvedValue(undefined);
  renderLogin();
  fireEvent.change(field(), { target: { value: "right-token" } });
  submit();
  await waitFor(() => expect(api.login).toHaveBeenCalledTimes(1));
  expect(api.login).toHaveBeenCalledWith("right-token");
});

it("does not post an empty token", () => {
  renderLogin();
  submit();
  expect(api.login).not.toHaveBeenCalled();
});

it("disables the button and shows a pending label while the login runs, and ignores a second submit", async () => {
  const pending = deferred<undefined>();
  api.login.mockReturnValue(pending.promise);
  renderLogin();
  fireEvent.change(field(), { target: { value: "slow-token" } });
  submit();
  const button = await screen.findByRole("button", { name: "Logging in..." });
  expect(button).toBeDisabled();
  expect(field()).toHaveValue("slow-token");
  fireEvent.submit(field().form as HTMLFormElement);
  expect(api.login).toHaveBeenCalledTimes(1);
  pending.resolve(undefined);
  await waitFor(() => expect(screen.getByRole("button", { name: "Log in" })).toBeEnabled());
});

it("shows an error for an invalid token, keeps the field, and stores the token nowhere", async () => {
  api.login.mockRejectedValue(new DashboardApiError("Invalid token", 401, "invalid_token"));
  const before = location.href;
  renderLogin();
  fireEvent.change(field(), { target: { value: "wrong-token" } });
  submit();
  expect(await screen.findByRole("alert")).toHaveTextContent("That token was not accepted. Check it and try again.");
  expect(field()).toHaveValue("wrong-token");
  expect(field()).toHaveAttribute("aria-invalid", "true");
  expect(screen.getByRole("button", { name: "Log in" })).toBeEnabled();
  expect(localStorage.length).toBe(0);
  expect(sessionStorage.length).toBe(0);
  expect(location.href).toBe(before);
});

it("shows the server message for any other failure", async () => {
  api.login.mockRejectedValue(new DashboardApiError("Login is not enabled", 404, "login_disabled"));
  renderLogin();
  fireEvent.change(field(), { target: { value: "any-token" } });
  submit();
  expect(await screen.findByRole("alert")).toHaveTextContent("Login is not enabled");
});
