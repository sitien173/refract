import { createContext, useContext } from "react";

export type JobDetailContextValue = {
  /** True for a host agent job: the Coordinator session that launched the agent manages it. */
  host: boolean;
};

/** Facts about the job that JobDetail shows, for controls it renders but does not build, such as JobActions. */
export const JobDetailContext = createContext<JobDetailContextValue | null>(null);

export const useJobDetailContext = () => useContext(JobDetailContext);
