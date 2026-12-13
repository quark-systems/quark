import React from "react";
import { createRoot } from "react-dom/client";
import "./console.css";
import { Console } from "./Console";

createRoot(document.getElementById("root")!).render(<React.StrictMode><Console /></React.StrictMode>);
