package main

import (
	"context"
	"fmt"
	"log/slog"
	"strings"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/ec2"
	ec2types "github.com/aws/aws-sdk-go-v2/service/ec2/types"
)

const (
	// diskDeletedTag marks a disk whose actor was deleted, with when (RFC 3339). Removing the tag keeps the disk for good.
	diskDeletedTag = "quark.dev/deleted-at"
	// diskClusterTag is put on every disk by the driver (--extra-tags), and is what the IAM policy goes by too.
	diskClusterTag = "quark.dev/cluster"
	// diskNameTag is the name a disk was asked for by, which the EBS CSI driver keeps on it.
	diskNameTag = "CSIVolumeName"
)

type diskEC2 interface {
	DescribeVolumes(context.Context, *ec2.DescribeVolumesInput, ...func(*ec2.Options)) (*ec2.DescribeVolumesOutput, error)
	CreateTags(context.Context, *ec2.CreateTagsInput, ...func(*ec2.Options)) (*ec2.CreateTagsOutput, error)
}

// trash keeps deleted actors' disks for a while: tagged at once, deleted by a sweep once keep has passed. The sweep is
// safe to run in several replicas: a disk that is already gone is what it wants.
type diskTrash struct {
	ec2     diskEC2
	cluster string
	keep    time.Duration
	now     func() time.Time
	remove  func(ctx context.Context, volumeID string) error
}

func (t *diskTrash) volumes(ctx context.Context, f ...ec2types.Filter) ([]ec2types.Volume, error) {
	in := &ec2.DescribeVolumesInput{Filters: append(f,
		ec2types.Filter{Name: aws.String("tag:" + diskClusterTag), Values: []string{t.cluster}})}
	var out []ec2types.Volume
	for {
		page, err := t.ec2.DescribeVolumes(ctx, in)
		if err != nil {
			return nil, err
		}
		out = append(out, page.Volumes...)
		if aws.ToString(page.NextToken) == "" {
			return out, nil
		}
		in.NextToken = page.NextToken
	}
}

// put marks the disk deleted. A retry leaves the first mark, and a disk that doesn't exist is deleted already. Substrate
// gives the name it asked for, not an id, when it never learned whether the disk was made.
func (t *diskTrash) put(ctx context.Context, volumeID string) error {
	by := ec2types.Filter{Name: aws.String("tag:" + diskNameTag), Values: []string{volumeID}}
	if strings.HasPrefix(volumeID, "vol-") {
		by = ec2types.Filter{Name: aws.String("volume-id"), Values: []string{volumeID}}
	}
	vols, err := t.volumes(ctx, by)
	if err != nil {
		return err
	}
	for _, v := range vols {
		if diskTag(v, diskDeletedTag) != "" {
			continue
		}
		if _, err := t.ec2.CreateTags(ctx, &ec2.CreateTagsInput{Resources: []string{aws.ToString(v.VolumeId)},
			Tags: []ec2types.Tag{{Key: aws.String(diskDeletedTag), Value: aws.String(t.now().UTC().Format(time.RFC3339))}}}); err != nil {
			return err
		}
		slog.Info("disk kept", "volume", aws.ToString(v.VolumeId), "for", t.keep.String())
	}
	return nil
}

func (t *diskTrash) sweepEvery(ctx context.Context, every time.Duration) {
	for {
		if err := t.sweep(ctx); err != nil {
			slog.Warn("sweep", "err", err)
		}
		select {
		case <-ctx.Done():
			return
		case <-time.After(every):
		}
	}
}

// sweep deletes the disks marked longer than keep ago. One still attached, or with a mark it can't read, is left alone.
func (t *diskTrash) sweep(ctx context.Context) error {
	vols, err := t.volumes(ctx, ec2types.Filter{Name: aws.String("tag-key"), Values: []string{diskDeletedTag}},
		ec2types.Filter{Name: aws.String("status"), Values: []string{string(ec2types.VolumeStateAvailable)}})
	if err != nil {
		return err
	}
	var failed error
	for _, v := range vols {
		id := aws.ToString(v.VolumeId)
		at, err := time.Parse(time.RFC3339, diskTag(v, diskDeletedTag))
		if err != nil {
			slog.Warn("disk has an unreadable mark; keeping it", "volume", id, "err", err)
			continue
		}
		if t.now().Sub(at) < t.keep {
			continue
		}
		if err := t.remove(ctx, id); err != nil {
			failed = fmt.Errorf("delete %s: %w", id, err)
			continue
		}
		slog.Info("disk deleted", "volume", id, "marked", at)
	}
	return failed
}

func diskTag(v ec2types.Volume, key string) string {
	for _, t := range v.Tags {
		if aws.ToString(t.Key) == key {
			return aws.ToString(t.Value)
		}
	}
	return ""
}
