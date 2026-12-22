import { Badge } from "@k1ss/components/badge";
import { Button } from "@k1ss/components/button";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@k1ss/components/table";
import { useState } from "react";

import type { DnsRecord } from "../schemas";

/** The DNS records a domain needs, each value ready to copy. */
export function DomainRecords({ domain, records }: { domain: string; records: DnsRecord[] }) {
  const [copyStatus, setCopyStatus] = useState("");

  async function copy(record: DnsRecord) {
    try {
      await navigator.clipboard.writeText(record.value);
      setCopyStatus(`${record.kind} value for ${record.name} copied.`);
    } catch {
      setCopyStatus("Select the value in the table to copy it.");
    }
  }

  if (records.length === 0) {
    return (
      <p className="text-muted-foreground text-sm">
        No records to publish yet: turn on Public entry for one of the cluster's machines, in the
        Network menu of the node.
      </p>
    );
  }

  return (
    <div className="flex min-w-0 flex-col gap-2">
      <p className="text-muted-foreground text-sm">
        Publish these records at the DNS provider of {domain}. The A records of{" "}
        <code className="font-mono">*.{domain}</code> are required.
      </p>
      <Table aria-label={`DNS records for ${domain}`}>
        <TableHeader>
          <TableRow>
            <TableHead>Name</TableHead>
            <TableHead>Type</TableHead>
            <TableHead>Value</TableHead>
            <TableHead>Need</TableHead>
            <TableHead>
              <span className="sr-only">Copy</span>
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {records.map((record) => (
            <TableRow key={`${record.name} ${record.kind} ${record.value}`}>
              <TableCell className="font-mono text-xs select-all">{record.name}</TableCell>
              <TableCell>{record.kind}</TableCell>
              <TableCell className="font-mono text-xs select-all">{record.value}</TableCell>
              <TableCell>
                <Badge variant={record.optional ? "outline" : "secondary"}>
                  {record.optional ? "Optional" : "Required"}
                </Badge>
              </TableCell>
              <TableCell className="text-right">
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  aria-label={`Copy the ${record.kind} value for ${record.name}`}
                  onClick={() => void copy(record)}
                >
                  Copy
                </Button>
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
      {copyStatus && (
        <p role="status" className="text-muted-foreground text-sm">
          {copyStatus}
        </p>
      )}
    </div>
  );
}
